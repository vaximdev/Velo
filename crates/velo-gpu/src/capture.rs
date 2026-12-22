//! Presented frames written to PNG files, to see what reaches the screen:
//! with `VELO_CAPTURE=<folder>`, every frame whose number is a power of
//! two (the frames the log reports) is saved as `frame-<n>.png`, at half
//! size. The target dumps, the operations, cells and bytes are in builds
//! with diagnostics only: for the frames `VELO_CAPTURE_FRAMES` lists with
//! `VELO_DUMP_TARGETS` set, and for a frame asked for on demand
//! ([`key`], F7; or a file named `now` in the folder).

use crate::hostmem;
use crate::hostmem::Pool;
use crate::queue;
use std::env;
use std::fs;
use std::io;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::thread::Builder;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// The folder frames go to, if capturing.
pub(crate) fn folder() -> Option<&'static PathBuf> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER
        .get_or_init(|| env::var_os("VELO_CAPTURE").map(PathBuf::from))
        .as_ref()
}

/// The frame asked for on demand ([`listed`]), `u64::MAX` for none.
static NOW: AtomicU64 = AtomicU64::new(u64::MAX);

/// Whether `frame` is one asked for on demand: the frame of [`NOW`] and,
/// with `VELO_CAPTURE_FRAMES=<n>`, the `n - 1` after it. For an event
/// no key press can be timed to (the first frames after a screen closes):
/// the key is pressed ahead of it and the event falls inside the run of
/// frames.
fn on_demand(frame: u64) -> bool {
    static FRAMES: OnceLock<u64> = OnceLock::new();
    let frames = *FRAMES.get_or_init(|| {
        env::var("VELO_CAPTURE_FRAMES")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|&item| item != 0)
            .unwrap_or(1)
    });
    let current_time = NOW.load(Ordering::Relaxed);
    current_time != u64::MAX && frame >= current_time && frame - current_time < frames
}

/// The capture key was pressed (`velo_hle`'s input: F7, in builds with
/// diagnostics): a frame is captured whole: its picture, its operations
/// and every target it writes ([`dump_targets`]; some thousand files,
/// during which the title stands).
///
/// The capture is of two presents' stretches, dumped at the second
/// ([`recorded`]): the title records a frame's lists up to a whole present
/// ahead of the one that shows them (of the 142 lists a world frame sent
/// between two presents, 93 were recorded before the first), so one
/// stretch holds from a tenth of a frame's operations to nearly all. The
/// stretch in hand is not taken: part of it is over.
pub fn key() {
    if folder().is_none() {
        tracing::warn!(
            "capture key: no capture folder (VELO_CAPTURE; CAPTURE=1 at the launch); nothing captured"
        );
        return;
    }
    let frame = queue::presented() + 3;
    NOW.store(frame, Ordering::Relaxed);
    tracing::debug!(
        frame,
        "capture key: this frame is captured with its targets"
    );
}

/// The capture that what is recorded now belongs to, `window` being the
/// frame the next present shows: that frame if it is captured
/// ([`listed`]), or the one after it when that one was asked for on demand
/// ([`key`]: its capture begins a present early).
#[cfg(feature = "diagnostics")]
fn recorded(window: u64) -> Option<u64> {
    if listed(window) {
        Some(window)
    } else {
        (NOW.load(Ordering::Relaxed) == window + 1).then_some(window + 1)
    }
}

/// Frames listed in `VELO_CAPTURE_FRAMES` (comma-separated): saved
/// too, and their draws traced at debug level.
pub(crate) fn listed(number: u64) -> bool {
    static LIST: OnceLock<Vec<u64>> = OnceLock::new();
    let named = LIST
        .get_or_init(|| {
            let list = env::var("VELO_CAPTURE_FRAMES").unwrap_or_default();
            list.split(',')
                .filter_map(|item| item.trim().parse().ok())
                .collect()
        })
        .contains(&number);
    // `VELO_CAPTURE_WORLD`: also the 2nd and the 6th frame after the first
    // one that ran 500 draws or more (a title's first 3D frames: their
    // numbers depend on how long the menus were shown), and the 30th and
    // the 80th (the title opens with a cutscene made in the
    // engine: later shots of it, in case the first is dark by design).
    // A file named `now` in the capture folder: a frame is captured (and
    // the file removed), as at the capture key ([`key`]).
    static CHECKED: AtomicU64 = AtomicU64::new(u64::MAX);
    use std::sync::atomic::Ordering::Relaxed;
    if CHECKED.swap(number, Relaxed) != number
        && let Some(f) = folder()
        && fs::remove_file(f.join("now")).is_ok()
    {
        NOW.store(number + 2, Relaxed);
    }
    let on_demand = on_demand(number);
    let first = WORLD.load(Ordering::Relaxed);
    let later = number.wrapping_sub(first);
    named || on_demand || first != u64::MAX && [2, 6, 30, 80].contains(&later)
}

/// With a capture folder, for the frames [`listed`]: `what` is added to
/// the frame's `frame-<n>-ops.txt`, one line per draw, dispatch, copy,
/// clear or drop in the order recorded (the title records on several threads, so
/// lines of different lists interleave; each names its list). The file
/// says which pass writes which target, to find the pass whose output
/// stays empty.
#[cfg(feature = "diagnostics")]
pub(crate) fn op(list: usize, subject: impl FnOnce() -> String) {
    use std::io::Write;
    let window = queue::presented() + 1;
    let frame = recorded(window).unwrap_or(window);
    if recorded(window).is_none() {
        // Before the world: the last lines are kept, and written out when
        // it starts (`before-world-ops.txt`): what the title drew just
        // before (the title shows a title card there, whose text
        // did not show).
        if world_on() && WORLD.load(Ordering::Relaxed) == u64::MAX {
            // At most 300 lines of a frame: the world's first frame alone
            // (thousands of operations, recorded before it is known to be
            // the world's) pushed everything before it out.
            static IN_FRAME: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));
            {
                let mut in_frame = IN_FRAME.lock().unwrap_or_else(|error| error.into_inner());
                if in_frame.0 != frame {
                    *in_frame = (frame, 0);
                }
                in_frame.1 += 1;
                if in_frame.1 > 300 {
                    return;
                }
            }
            let subject = subject();
            let mut ring = RING.lock().unwrap_or_else(|error| error.into_inner());
            if ring.len() >= RING_LINES {
                ring.pop_front();
            }
            ring.push_back(format!("frame {frame} list {list:#x} {subject}"));
        }
        return;
    }
    let Some(folder) = folder() else {
        return;
    };
    // The newest frames' files, each with its count of lines. More than one
    // stays open: the title records on several threads, and one that took
    // its frame before a present adds its line after another has begun the
    // next frame's file. With one file, made anew whenever the frame
    // changed, that late line emptied the file of the frame before: of
    // frames captured in a row, every one but the first and the last kept
    // a dozen lines.
    static FILES: std::sync::Mutex<Vec<(u64, u64, std::fs::File)>> =
        std::sync::Mutex::new(Vec::new());
    const OPEN: usize = 3;
    let subject = subject();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    let location = match files.iter().position(|file| file.0 == frame) {
        Some(location) => location,
        // A frame older than every open one: its file is closed and is not made anew.
        None if files.iter().any(|file| file.0 > frame) => return,
        None => {
            let Ok(created) = std::fs::File::create(folder.join(format!("frame-{frame}-ops.txt")))
            else {
                return;
            };
            if files.len() == OPEN {
                files.remove(0);
            }
            files.push((frame, 0, created));
            files.len() - 1
        }
    };
    let (_, n, f) = &mut files[location];
    *n += 1;
    let _ = writeln!(f, "{n} list {list:#x} {subject}");
    LAST_OP.with(|l| l.set(*n));
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// The number of the last line this thread added with [`op`].
    static LAST_OP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The number, in the frame's `frame-<n>-ops.txt`, of the last line this
/// thread added.
#[cfg(feature = "diagnostics")]
pub(crate) fn last_op() -> u64 {
    LAST_OP.with(std::cell::Cell::get)
}

/// Runs `f`, whose lines [`last_op`] does not name: the number stays the
/// line before them (a wait recorded for a draw already noted).
#[cfg(feature = "diagnostics")]
pub(crate) fn keep_last_op<R>(callback: impl FnOnce() -> R) -> R {
    let latest = last_op();
    let f_result = callback();
    LAST_OP.with(|l| l.set(latest));
    f_result
}

/// The last lines of [`op`] before the world.
#[cfg(feature = "diagnostics")]
static RING: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
#[cfg(feature = "diagnostics")]
const RING_LINES: usize = 6000;

/// Whether `VELO_CAPTURE_WORLD` is set.
fn world_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env::var_os("VELO_CAPTURE_WORLD").is_some())
}

/// The first frame that ran 500 draws or more (`VELO_CAPTURE_WORLD`).
static WORLD: AtomicU64 = AtomicU64::new(u64::MAX);

/// At the present of `frame`: the draws run on the host so far.
pub(crate) fn frame_drew(frame: u64, drawn: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static LAST: AtomicU64 = AtomicU64::new(0);
    let earlier = LAST.swap(drawn, Relaxed);
    if world_on()
        && drawn.saturating_sub(earlier) >= 500
        && WORLD
            .compare_exchange(u64::MAX, frame, Relaxed, Relaxed)
            .is_ok()
    {
        tracing::debug!(
            frame,
            "capture: the first frame of 500 draws or more; frames {} and {} are captured",
            frame + 2,
            frame + 6
        );
        #[cfg(feature = "diagnostics")]
        if let Some(folder) = folder() {
            let lines: Vec<String> =
                mem::take(&mut *RING.lock().unwrap_or_else(|error| error.into_inner())).into();
            let _ = fs::write(
                folder.join("before-world-ops.txt"),
                lines.join(
                    "
",
                ),
            );
        }
    }
}

/// Whether frame `n` is saved.
pub(crate) fn wanted(number: u64) -> bool {
    // Before the world, with `VELO_CAPTURE_WORLD`: every 16th frame too
    // (small pictures of menus, loading screens and title cards).
    let before_world =
        world_on() && number.is_multiple_of(16) && WORLD.load(Ordering::Relaxed) == u64::MAX;
    // In the world: every 8th frame's picture, a timeline of the opening
    // cutscene (its shots do not fall on the same frame numbers from run to
    // run, so single frames cannot be compared between runs).
    // `VELO_CAPTURE_WORLD_EVERY=<n>`: every nth instead (a fault that
    // shows for a few frames).
    static EVERY: OnceLock<u64> = OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        let and_then_result = env::var("VELO_CAPTURE_WORLD_EVERY")
            .ok()
            .and_then(|value| value.trim().parse().ok());
        and_then_result.filter(|&item| item != 0).unwrap_or(8)
    });
    let first = WORLD.load(Ordering::Relaxed);
    let in_world =
        world_on() && first != u64::MAX && number > first && (number - first).is_multiple_of(every);
    folder().is_some() && (number.is_power_of_two() || listed(number) || before_world || in_world)
}

/// Saves 8-bit RGBA or BGRA rows (`pitch` bytes apart) as frame `n`.
pub(crate) fn save(
    number: u64,
    width: u32,
    height: u32,
    pitch: usize,
    bgra: bool,
    table_rows: &[u8],
) {
    save_as(
        &format!("frame-{number}"),
        width,
        height,
        pitch,
        bgra,
        table_rows,
    );
}

/// Saves 8-bit RGBA or BGRA rows as `<name>.png`, at half size. The rows
/// are taken here; the picture is compressed and written by a thread of
/// its own (on the submitting thread that was 18% of its time with every
/// 8th frame saved: a run's profile).
fn save_as(name: &str, width: u32, height: u32, pitch: usize, bgra: bool, table_rows: &[u8]) {
    let Some(folder) = folder() else { return };
    let (w, h) = ((width / 2).max(1), (height / 2).max(1));
    // Filter byte 0 per row, then RGB of every other pixel of every other row.
    let mut raw_value = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for index in 0..h as usize {
        raw_value.push(0);
        let table_row = &table_rows[(2 * index).min(height as usize - 1) * pitch..];
        for this_index in 0..w as usize {
            let p = &table_row[(2 * this_index).min(width as usize - 1) * 4..][..3];
            if bgra {
                raw_value.extend([p[2], p[1], p[0]]);
            } else {
                raw_value.extend_from_slice(p);
            }
        }
    }
    let path = folder.join(format!("{name}.png"));
    let write = move || {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut header = Vec::new();
        header.extend(w.to_be_bytes());
        header.extend(h.to_be_bytes());
        header.extend([8, 2, 0, 0, 0]); // 8-bit RGB
        chunk(&mut png, b"IHDR", &header);
        let mut compressed = vec![0u8; zlib_rs::compress_bound(raw_value.len())];
        let (idat, rc) =
            zlib_rs::compress_slice(&mut compressed, &raw_value, zlib_rs::DeflateConfig::new(3));
        debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        chunk(&mut png, b"IDAT", idat);
        chunk(&mut png, b"IEND", &[]);
        match fs::write(&path, png) {
            Ok(()) => tracing::trace!(path = %path.display(), "capture: picture saved"),
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "capture: picture not saved")
            }
        }
    };
    if let Err(e) = Builder::new().name("capture".into()).spawn(write) {
        tracing::warn!(error = %e, "capture: picture not saved; no thread for it");
    }
}

/// Writes 8-bit RGB pixels (`w` x `h`, rows top first) as a PNG at `path` (used by `crate::hdrshot`).
pub(crate) fn write_png(file_path: &Path, w: u32, number: u32, rgb: Vec<u8>) -> io::Result<()> {
    fs::write(file_path, png_bytes(w, number, &rgb))
}

#[inline]
fn paeth(number: u8, this_number: u8, inner_number: u8) -> u8 {
    let first = i32::from(number);
    let second = i32::from(this_number);
    let c = i32::from(inner_number);
    let p = first + second - c;
    let pa = (p - first).abs();
    let pb = (p - second).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        first as u8
    } else if pb <= pc {
        second as u8
    } else {
        c as u8
    }
}

/// `w` x `h` 8-bit RGB rows as a PNG file's bytes (PNG Filter Type 4: Paeth).
pub(crate) fn png_bytes(w: u32, number: u32, rgb: &[u8]) -> Vec<u8> {
    let table_row = w as usize * 3;
    let mut raw_value = Vec::with_capacity((table_row + 1) * number as usize);
    for index in 0..number as usize {
        let current = &rgb[index * table_row..(index + 1) * table_row];
        let previous = if index > 0 {
            Some(&rgb[(index - 1) * table_row..index * table_row])
        } else {
            None
        };
        raw_value.push(4); // Paeth filter
        for this_index in 0..table_row {
            let first = if this_index >= 3 {
                current[this_index - 3]
            } else {
                0
            };
            let map_or_result = previous.map_or(0, |this_previous| this_previous[this_index]);
            let c = if this_index >= 3 {
                previous.map_or(0, |this_previous| this_previous[this_index - 3])
            } else {
                0
            };
            raw_value.push(current[this_index].wrapping_sub(paeth(first, map_or_result, c)));
        }
    }
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(w.to_be_bytes());
    header.extend(number.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &header);
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw_value.len())];
    let (idat, _) =
        zlib_rs::compress_slice(&mut compressed, &raw_value, zlib_rs::DeflateConfig::new(6));
    chunk(&mut png, b"IDAT", idat);
    chunk(&mut png, b"IEND", &[]);
    png
}

/// Encodes `w` x `h` 8-bit RGB rows as a WIC JPEG (default Q88) on Windows.
/// Returns `None` on non-Windows or if WIC is unavailable so callers can fall back cleanly.
#[cfg(windows)]
pub(crate) fn jpeg_bytes(w: u32, number: u32, rgb: &[u8], quality: f32) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, IPropertyBag2};
    use windows::Win32::System::Com::*;
    use windows::core::{GUID, HRESULT, Interface};

    let expected = (w as usize).checked_mul(number as usize)?.checked_mul(3)?;
    if w == 0 || number == 0 || rgb.len() < expected {
        return None;
    }

    // Convert RGB24 -> BGR24 with 4-byte aligned stride (WIC JPEG universally supports 24bppBGR).
    let raw_stride = w as usize * 3;
    let stride = (raw_stride + 3) & !3;
    let mut bgr = vec![0u8; stride * number as usize];
    for index in 0..number as usize {
        let source_row = &rgb[index * raw_stride..(index + 1) * raw_stride];
        let target_row = &mut bgr[index * stride..index * stride + raw_stride];
        for (chunk, d) in source_row
            .chunks_exact(3)
            .zip(target_row.chunks_exact_mut(3))
        {
            d[0] = chunk[2];
            d[1] = chunk[1];
            d[2] = chunk[0];
        }
    }

    #[repr(C)]
    struct RawPropBag2 {
        dw_type: u32,
        vt: u16,
        cf_type: u16,
        dw_hint: u32,
        pstr_name: *mut u16,
        clsid: GUID,
    }

    #[repr(C)]
    struct RawVariantF32 {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        flt: f32,
        _pad: [u32; 3],
    }

    // SAFETY: COM objects created and used strictly on the caller worker thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let memory_stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).ok()?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, ptr::null())
            .ok()?;
        encoder
            .Initialize(&memory_stream, WICBitmapEncoderNoCache)
            .ok()?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        let mut props: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut props).ok()?;
        let frame = frame?;
        if let Some(bag) = props.as_ref() {
            // Set ImageQuality = quality (VT_R4 = 4) via IPropertyBag2::Write (vtable slot 4).
            let mut prop_name: Vec<u16> = "ImageQuality ".encode_utf16().collect();
            let raw_prop_bag2 = RawPropBag2 {
                dw_type: 0,
                vt: 0,
                cf_type: 0,
                dw_hint: 0,
                pstr_name: prop_name.as_mut_ptr(),
                clsid: GUID::zeroed(),
            };
            let variable = RawVariantF32 {
                vt: 4, // VT_R4
                r1: 0,
                r2: 0,
                r3: 0,
                flt: quality.clamp(0.1, 1.0),
                _pad: [0; 3],
            };
            type WriteFn = unsafe extern "system" fn(
                *mut std::ffi::c_void,
                u32,
                *const RawPropBag2,
                *const RawVariantF32,
            ) -> HRESULT;
            let raw_value = bag.as_raw();
            let vtable = *(raw_value as *const *const usize);
            let write_fn: WriteFn = mem::transmute(*vtable.add(4));
            let _ = write_fn(raw_value, 1, &raw_prop_bag2, &variable);
        }
        frame.Initialize(props.as_ref()).ok()?;
        frame.SetSize(w, number).ok()?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format).ok()?;
        if format != GUID_WICPixelFormat24bppBGR {
            return None;
        }
        frame.WritePixels(number, stride as u32, &bgr).ok()?;
        frame.Commit().ok()?;
        encoder.Commit().ok()?;

        let mut stat = STATSTG::default();
        memory_stream.Stat(&mut stat, STATFLAG_NONAME).ok()?;
        let length = usize::try_from(stat.cbSize).ok()?;
        if length < 4 || length > (16 << 20) {
            return None;
        }
        memory_stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut output = vec![0u8; length];
        let mut read = 0u32;
        let status_code =
            memory_stream.Read(output.as_mut_ptr().cast(), length as u32, Some(&mut read));
        if status_code.is_err() || read == 0 {
            return None;
        }
        output.truncate(read as usize);
        (output.len() >= 4 && output[0] == 0xFF && output[1] == 0xD8).then_some(output)
    }
}

#[cfg(not(windows))]
pub(crate) fn jpeg_bytes(_w: u32, _h: u32, _rgb: &[u8], _quality: f32) -> Option<Vec<u8>> {
    None
}

fn chunk(png: &mut Vec<u8>, category: &[u8; 4], raw_bytes: &[u8]) {
    png.extend((raw_bytes.len() as u32).to_be_bytes());
    let begin = png.len();
    png.extend(category);
    png.extend(raw_bytes);
    let crc = crc32(&png[begin..]);
    png.extend(crc.to_be_bytes());
}

fn crc32(raw_bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in raw_bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// Records a copy of `texture` (in the copy-source state) into a
/// readback buffer.
pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    read_back_of(device, list, texture, 0)
}

/// Records a copy of `texture` (already in `COPY_SOURCE`) into a reusable readback slot
/// (`Pool::Diagnostics`), allocating or growing the slot only if needed. Zero VRAM cost.
pub(crate) fn read_back_into(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    reusable: &mut Option<(ID3D12Resource, u64)>,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0u64;
    // SAFETY: a live texture; outputs for subresource 0.
    unsafe {
        let descriptor = texture.GetDesc();
        device.GetCopyableFootprints(
            &descriptor,
            0,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
    }
    if total == 0 {
        return None;
    }
    let need_allocation = reusable.as_ref().is_none_or(|(_, limit)| *limit < total);
    if need_allocation {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain readback buffer creation.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut buffer,
                )
                .ok()?;
        }
        let buffer = buffer?;
        hostmem::committed(Pool::Diagnostics, &heap, &buffer);
        *reusable = Some((buffer, total));
    }
    let buffer = reusable.as_ref()?.0.clone();
    // SAFETY: open list; live source texture in COPY_SOURCE and readback buffer in COPY_DEST.
    unsafe {
        let destination = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let origin = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        list.CopyTextureRegion(&destination, 0, 0, 0, &origin, None);
    }
    Some((buffer, footprint))
}

/// As [`read_back`], of subresource `sub` (the stencil plane of a
/// one-level, one-slice depth-stencil texture is subresource 1).
fn read_back_of(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    sub: u32,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: a live texture; outputs for one subresource.
    unsafe {
        let descriptor = texture.GetDesc();
        device.GetCopyableFootprints(
            &descriptor,
            sub,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        hostmem::committed(Pool::Diagnostics, &heap, &buffer);
        let destination = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let origin = D3D12_TEXTURE_COPY_LOCATION {
            pResource: mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: sub,
            },
        };
        list.CopyTextureRegion(&destination, 0, 0, 0, &origin, None);
        Some((buffer, footprint))
    }
}

/// Saves a frame read back by [`read_back`] (8-bit color only).
#[inline(never)]
pub(crate) fn save_read_back(
    frame: u64,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let f = footprint.Footprint;
    let bgra = match f.Format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => false,
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => true,
        other => {
            tracing::warn!(
                format = other.0,
                "capture: picture not saved; not 8-bit colour"
            );
            return;
        }
    };
    let mut payload = ptr::null_mut();
    // SAFETY: the copy finished (every submission is waited for); the
    // mapping spans the footprint's rows.
    unsafe {
        if buffer.Map(0, None, Some(&mut payload)).is_err() {
            return;
        }
        let length = f.RowPitch as usize * f.Height as usize;
        let table_rows = slice::from_raw_parts(payload.cast::<u8>(), length);
        save(
            frame,
            f.Width,
            f.Height,
            f.RowPitch as usize,
            bgra,
            table_rows,
        );
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
/// Title textures a dumped frame ([`dumped`]) renders to or writes, in
/// first-use order, saved
/// at that frame's present as `frame-<n>-<i>-<resource>-<w>x<h>-f<format>.png`
/// (what each holds at the end of the frame; formats normalized to show
/// structure: floats scaled by their largest value, depth by its range).
/// The host copies are held: the title may release a target before the
/// frame is presented.
static TARGETS: std::sync::Mutex<Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)>> =
    std::sync::Mutex::new(Vec::new());

/// Whether the targets, cells and bytes of what is recorded now (`window`:
/// the frame the next present shows) are dumped: a capture asked for on
/// demand ([`key`], the file `now`), or with `VELO_DUMP_TARGETS` set
/// every captured frame ([`recorded`]).
#[cfg(feature = "diagnostics")]
fn dumped(window: u64) -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    // `recorded` first: its `listed` is what finds the file.
    recorded(window).is_some_and(|frame| {
        folder().is_some()
            && (on_demand(frame) || *ALL.get_or_init(|| env::var_os("VELO_DUMP_TARGETS").is_some()))
    })
}

#[cfg(feature = "diagnostics")]
/// Notes a title texture the frame being built renders to or writes.
pub(crate) fn note_target(resource: crate::object::This) {
    if resource.is_null() || !dumped(queue::presented() + 1) {
        return;
    }
    let mut targets = TARGETS.lock().unwrap_or_else(|error| error.into_inner());
    if !targets.iter().any(|&(item, _)| item == resource as usize)
        && let Some(duplicate) = crate::resource::host_copy(resource)
    {
        targets.push((resource as usize, duplicate));
    }
}

#[cfg(feature = "diagnostics")]
/// At the present of frame `frame`: saves the noted targets.
pub(crate) fn dump_targets(frame: u64) {
    let targets = mem::take(&mut *TARGETS.lock().unwrap_or_else(|error| error.into_inner()));
    let Some(host) = crate::host::host() else {
        return;
    };
    for (index, (resource, duplicate)) in targets.iter().enumerate() {
        let texture = &duplicate.texture;
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        if d.SampleDesc.Count > 1 || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
            continue;
        }
        dump_one(
            host,
            duplicate,
            frame,
            index,
            *resource as crate::object::This,
            &d,
        );
    }
    #[cfg(feature = "diagnostics")]
    dump_cells(frame);
    #[cfg(feature = "diagnostics")]
    dump_bytes(frame);
}

/// One entry of `VELO_DUMP_DRAW_BYTES`: a shader hash (a prefix of it)
/// and the views to read at an offset another view's word gives.
#[cfg(feature = "diagnostics")]
pub(crate) struct BytesWanted {
    pub(crate) hash: String,
    pub(crate) follows: Vec<Follow>,
}

/// `target@source.word[>>shift][&mask][*scale][#len][^count/stride]`: `len`
/// bytes (64 unless given) of view `target` from byte `((value >> shift) &
/// mask) * scale`, `value` being the 32-bit word number `word` of view
/// `source` in title memory when the draw is recorded. Views are named as
/// in the op record (`s1+8`, `root3`, `u8`). With `^count/stride`, the same
/// for each of `count` elements of `source`, `stride` bytes apart (element
/// `e`'s word at byte `e * stride + word * 4`).
///
/// Target `slot` (`slot@source.word...`, `#len` unused): instead of bytes,
/// what the view heap's slot at that index holds on the host
/// (`HostHeap::describe_pick`), each distinct index once with the elements
/// that name it.
///
/// With `pick`, written `heap@u<index>&<slot mask>>><shift>&<element
/// mask>*scale#len`: the buffer view at the view heap's slot `value & slot
/// mask`, `value` being user data `index`, from byte `((value >> shift) &
/// element mask) * scale` (a list a program picks from the heap by a
/// packed word).
#[cfg(feature = "diagnostics")]
pub(crate) struct Follow {
    pub(crate) target: String,
    pub(crate) source: String,
    pub(crate) word: u64,
    pub(crate) shift: u32,
    pub(crate) mask: u64,
    pub(crate) scale: u64,
    pub(crate) len: u64,
    /// Elements of `source` and the bytes between them (1, 0 unless given).
    pub(crate) count: u64,
    pub(crate) stride: u64,
    pub(crate) pick: Option<Pick>,
}

/// The most elements one follow repeats over.
#[cfg(feature = "diagnostics")]
pub(crate) const FOLLOW_ELEMENTS: u64 = 1 << 16;

/// The heap pick of a [`Follow`]: the user data's index, the mask that
/// gives the heap slot, and the shift and mask that give the element.
#[cfg(feature = "diagnostics")]
pub(crate) struct Pick {
    pub(crate) user: u32,
    pub(crate) slot_mask: u64,
    pub(crate) shift: u32,
    pub(crate) element_mask: u64,
}

/// The most bytes one follow reads, over all its elements (a ring of
/// records: the sea's patch records are 361,200 bytes, its 496-byte
/// entries at s1+32 719,200).
#[cfg(feature = "diagnostics")]
pub(crate) const FOLLOW_MOST: u64 = 1 << 20;

/// `VELO_DUMP_DRAW_BYTES=<hash>[:<follow>...][,...]`, parsed once.
#[cfg(feature = "diagnostics")]
fn bytes_switch() -> &'static [BytesWanted] {
    static WANTED: OnceLock<Vec<BytesWanted>> = OnceLock::new();
    WANTED.get_or_init(|| {
        let contents = env::var("VELO_DUMP_DRAW_BYTES").unwrap_or_default();
        let resource_view = |text: &str| {
            let number = |this_text: &str| !this_text.is_empty() && this_text.bytes().all(|byte| byte.is_ascii_digit());
            text.strip_prefix("root").is_some_and(number)
                || text.strip_prefix('u').is_some_and(number)
                || text.strip_prefix('s').and_then(|value| value.split_once('+')).is_some_and(|(left, right)| number(left) && number(right))
        };
        let follow = |text: &str| -> Option<Follow> {
            let (f, total, stride) = match text.split_once('^') {
                Some((f, repeat)) => {
                    let (total, stride) = repeat.split_once('/')?;
                    let total = total.parse::<u64>().ok().filter(|&item| item != 0)?.min(FOLLOW_ELEMENTS);
                    (f, total, stride.parse::<u64>().ok()?)
                }
                None => (text, 1, 0),
            };
            let (f, length) = match f.split_once('#') {
                Some((f, length)) => (f, length.parse::<u64>().ok().filter(|&item| item != 0)?.min(FOLLOW_MOST)),
                None => (f, 64),
            };
            let (target, remainder) = f.split_once('@')?;
            if target == "heap" {
                let (remainder, factor) = remainder.split_once('*').unwrap_or((remainder, "1"));
                let (user, remainder) = remainder.strip_prefix('u')?.split_once('&')?;
                let (slot_mask, remainder) = remainder.split_once(">>")?;
                let (shift, element_mask) = remainder.split_once('&')?;
                if total != 1 {
                    return None;
                }
                return Some(Follow {
                    target: target.to_owned(),
                    source: format!("u{user}"),
                    word: 0,
                    shift: 0,
                    mask: u64::from(u32::MAX),
                    scale: factor.parse().ok()?,
                    len: length,
                    count: total,
                    stride,
                    pick: Some(Pick {
                        user: user.parse().ok()?,
                        slot_mask: slot_mask.parse().ok()?,
                        shift: shift.parse().ok().filter(|&item| item < 32)?,
                        element_mask: element_mask.parse().ok()?,
                    }),
                });
            }
            let (source, remainder) = remainder.rsplit_once('.')?;
            let (remainder, factor) = remainder.split_once('*').unwrap_or((remainder, "1"));
            let (remainder, bit_mask) = match remainder.split_once('&') {
                Some((remainder, bit_mask)) => (remainder, bit_mask.parse().ok()?),
                None => (remainder, u64::from(u32::MAX)),
            };
            let (data_word, shift) = match remainder.split_once(">>") {
                Some((data_word, shift)) => (data_word, shift.parse().ok().filter(|&item| item < 32)?),
                None => (remainder, 0),
            };
            let follow = Follow {
                target: target.to_owned(),
                source: source.to_owned(),
                word: data_word.parse().ok()?,
                shift,
                mask: bit_mask,
                scale: factor.parse().ok()?,
                len: length,
                count: total,
                stride,
                pick: None,
            };
            ((target == "slot" || resource_view(target)) && resource_view(source)).then_some(follow)
        };
        let mut out = Vec::new();
        for entry in contents.split(',').map(str::trim).filter(|item| !item.is_empty()) {
            let mut pieces = entry.split(':');
            let digest = pieces.next().unwrap_or_default().to_ascii_lowercase();
            let mut follows = Vec::new();
            for f in pieces {
                match follow(f) {
                    Some(f) => follows.push(f),
                    None => tracing::warn!(
                        entry,
                        follow = f,
                        "VELO_DUMP_DRAW_BYTES: a follow is \
                         <view or slot>@<view>.<word>[>><shift>][&<mask>][*<scale>][#<bytes>][^<count>/<stride>], \
                         views s<slot>+<dword>, root<slot> or u<index>, or \
                         heap@u<index>&<slot mask>>><shift>&<element mask>[*<scale>][#<bytes>] (numbers decimal); \
                         this one is left out"
                    ),
                }
            }
            out.push(BytesWanted { hash: digest, follows });
        }
        if !out.is_empty() {
            tracing::debug!(
                programs = out.len(),
                "VELO_DUMP_DRAW_BYTES: in dumped frames, the draws of these programs get the first bytes of each \
                 buffer they read, host copy and title memory, in frame-<n>-bytes.txt"
            );
        }
        out
    })
}

/// The entries of `VELO_DUMP_DRAW_BYTES`, in a frame whose targets are
/// dumped; `None` otherwise (and always with the switch unset).
#[cfg(feature = "diagnostics")]
pub(crate) fn bytes_wanted() -> Option<&'static [BytesWanted]> {
    let desired = bytes_switch();
    (!desired.is_empty() && dumped(queue::presented() + 1)).then_some(desired)
}

/// Bytes read of a view, at most: a pass's whole block of constants (the
/// exposure programs' is 1392 bytes, its switches from byte 0x3f0 on).
#[cfg(feature = "diagnostics")]
pub(crate) const BYTES_SLOT: u64 = 2048;
/// Slots of the readback buffer of [`draw_bytes`] (8 MiB).
#[cfg(feature = "diagnostics")]
const BYTES_SLOTS: u64 = 1 << 12;

/// A view [`draw_bytes`] is to read: its name and kind (`s1+8 srv`), the
/// title address and the bytes to read there (at most [`BYTES_SLOT`]),
/// what else to say of it, and where the host holds the bytes (buffer,
/// offset, what the buffer is, the bytes of the view's memory it holds
/// from there) or why that is not read.
#[cfg(feature = "diagnostics")]
pub(crate) struct ByteView {
    pub(crate) label: String,
    pub(crate) address: u64,
    pub(crate) len: u64,
    pub(crate) note: String,
    pub(crate) host: Result<(ID3D12Resource, u64, String, u64), String>,
}

/// A view as read: the title's bytes (none: unreadable), and the host's
/// slot and bytes copied there with what the buffer is, or why not.
#[cfg(feature = "diagnostics")]
struct ByteRead {
    label: String,
    address: u64,
    len: u64,
    note: String,
    title: Option<Vec<u8>>,
    host: Result<(u64, u64, String), String>,
}

/// The draws of the named programs in the dumped frames.
#[cfg(feature = "diagnostics")]
struct Bytes {
    buffer: ID3D12Resource,
    /// Slots handed out.
    next: u64,
    /// Per draw: frame, its line in the frame's operations, the stage,
    /// lines that are not views, its views.
    draws: Vec<(u64, u64, String, Vec<String>, Vec<ByteRead>)>,
    /// Views whose host bytes were not read for want of slots.
    full: u64,
}

#[cfg(feature = "diagnostics")]
static BYTE_READS: std::sync::Mutex<Option<Bytes>> = std::sync::Mutex::new(None);

/// With `VELO_DUMP_DRAW_BYTES`, before a draw (line `op` of the frame's
/// operations) of `stage`: reads each of `views` in title memory now, and
/// records on `list` copies of the host's bytes into the readback buffer,
/// for `frame-<n>-bytes.txt` ([`dump_bytes`]). `notes`: lines to print
/// with the draw.
#[cfg(feature = "diagnostics")]
pub(crate) fn draw_bytes(
    host_list: &crate::host::HostList,
    operation: u64,
    stage: String,
    notes: Vec<String>,
    views: Vec<ByteView>,
) {
    let window = queue::presented() + 1;
    let frame = recorded(window).unwrap_or(window);
    let mut lock_guard = BYTE_READS.lock().unwrap_or_else(|error| error.into_inner());
    if lock_guard.is_none() {
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: BYTES_SLOT * BYTES_SLOTS,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let Some(host) = crate::host::host() else {
            return;
        };
        // SAFETY: plain creation.
        let created = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        let Some(buffer) = buffer.filter(|_| created.is_ok()) else {
            tracing::warn!("VELO_DUMP_DRAW_BYTES: the readback buffer could not be made");
            return;
        };
        hostmem::committed(Pool::Diagnostics, &heap, &buffer);
        *lock_guard = Some(Bytes {
            buffer,
            next: 0,
            draws: Vec::new(),
            full: 0,
        });
    }
    let Some(raw_bytes) = lock_guard.as_mut() else {
        return;
    };
    let mut barrier = false;
    let mut reads = Vec::with_capacity(views.len());
    for resource_view in views {
        let length = resource_view.len.min(BYTES_SLOT);
        let mut title = vec![0u8; length as usize];
        let title = (resource_view.address != 0
            && crate::host::read_title(resource_view.address as *const u8, &mut title))
        .then_some(title);
        let host = resource_view.host.and_then(|(buffer, displacement, subject, retained)| {
            // SAFETY: a live resource.
            let width = unsafe { buffer.GetDesc() }.Width;
            // No further than the buffer, nor than what it holds of the
            // view's memory (past that are another copy's bytes).
            let n = length.min(width.saturating_sub(displacement)).min(retained);
            if n == 0 {
                return Err(format!(
                    "{subject}: offset {displacement:#x} past its end ({width:#x}), or nothing held there"
                ));
            }
            if raw_bytes.next >= BYTES_SLOTS {
                raw_bytes.full += 1;
                return Err(format!("{subject}: no room left in the readback buffer"));
            }
            let slot = raw_bytes.next;
            raw_bytes.next += 1;
            // What shaders of the list wrote before, first.
            if !barrier {
                crate::barriers::wait(host_list, crate::barriers::Wait::Dump);
                barrier = true;
            }
            host_list.mark_work();
            // SAFETY: an open list; both buffers live, the ranges inside
            // them (cut above).
            unsafe {
                host_list.list.CopyBufferRegion(
                    &raw_bytes.buffer,
                    slot * BYTES_SLOT,
                    &buffer,
                    displacement,
                    n,
                )
            };
            Ok((slot, n, format!("{subject}+{displacement:#x}")))
        });
        reads.push(ByteRead {
            label: resource_view.label,
            address: resource_view.address,
            len: length,
            note: resource_view.note,
            title,
            host,
        });
    }
    raw_bytes
        .draws
        .push((frame, operation, stage, notes, reads));
}

/// At the present of frame `frame`, every submission having run: writes
/// `frame-<n>-bytes.txt`, per draw [`draw_bytes`] noted (by its line in
/// `frame-<n>-ops.txt`) each view's bytes in title memory and in the host's
/// copy, marked where the two differ, and logs the counts.
#[cfg(feature = "diagnostics")]
fn dump_bytes(frame: u64) {
    use std::fmt::Write as _;
    use std::io::Write as _;
    let mut lock_guard = BYTE_READS.lock().unwrap_or_else(|error| error.into_inner());
    let (Some(raw_bytes), Some(folder)) = (lock_guard.as_mut(), folder()) else {
        return;
    };
    let (mut mine, later): (Vec<_>, Vec<_>) = raw_bytes
        .draws
        .drain(..)
        .partition(|this_draw| this_draw.0 <= frame);
    raw_bytes.draws = later;
    let full = mem::take(&mut raw_bytes.full);
    let consumed = raw_bytes.next;
    if raw_bytes.draws.is_empty() {
        raw_bytes.next = 0;
    }
    if mine.is_empty() {
        return;
    }
    mine.sort_by_key(|this_mine| this_mine.1);
    let mut payload = ptr::null_mut();
    // SAFETY: the copies finished; the mapping spans the slots handed out.
    let host: &[u8] = unsafe {
        if raw_bytes.buffer.Map(0, None, Some(&mut payload)).is_err() {
            tracing::warn!(
                frame,
                "VELO_DUMP_DRAW_BYTES: the readback buffer could not be mapped"
            );
            return;
        }
        slice::from_raw_parts(payload.cast::<u8>(), (BYTES_SLOT * consumed) as usize)
    };
    let data_words = |this_bytes: &[u8]| {
        let mut s = String::new();
        for chunk in this_bytes.chunks(4) {
            match <[u8; 4]>::try_from(chunk) {
                Ok(w) => {
                    let _ = write!(s, " {:08x}", u32::from_le_bytes(w));
                }
                Err(_) => {
                    s.push(' ');
                    for byte in chunk {
                        let _ = write!(s, "{byte:02x}");
                    }
                }
            }
        }
        s
    };
    let (mut views, mut unread, mut untitled, mut differ) = (0u64, 0u64, 0u64, 0u64);
    let mut contents = String::new();
    for (_, operation, stage, notes, reads) in &mine {
        let _ = writeln!(contents, "op {operation} stage {stage}");
        for this_note in notes {
            let _ = writeln!(contents, "  {this_note}");
        }
        for this_read in reads {
            views += 1;
            let ours = this_read.host.as_ref().ok().map(|&(slot, item, _)| {
                let location = (slot * BYTES_SLOT) as usize;
                &host[location..location + item as usize]
            });
            let _ = write!(
                contents,
                "  {} {:#x} {} bytes",
                this_read.label, this_read.address, this_read.len
            );
            if !this_read.note.is_empty() {
                let _ = write!(contents, " ({})", this_read.note);
            }
            match (&this_read.title, ours, &this_read.host) {
                (Some(title), Some(ours), Ok((_, _, subject))) => {
                    let common = title.len().min(ours.len());
                    let different = (0..common)
                        .filter(|&this_index| title[this_index] != ours[this_index])
                        .count();
                    if different == 0 {
                        let cut = if ours.len() < title.len() {
                            " (host cut at the end of what it holds)"
                        } else {
                            ""
                        };
                        let _ = writeln!(
                            contents,
                            " host {subject}: same{cut}\n    both {}",
                            data_words(title)
                        );
                    } else {
                        differ += 1;
                        let _ = writeln!(
                            contents,
                            " host {subject}: DIFFERS ({different} of {common} bytes)\n    title{}\n    host {}",
                            data_words(title),
                            data_words(ours)
                        );
                    }
                }
                (title, ours, host) => {
                    let host_what = match host {
                        Ok((_, _, subject)) => format!("host {subject}"),
                        Err(reason) => {
                            unread += 1;
                            format!("host not read: {reason}")
                        }
                    };
                    if title.is_none() {
                        untitled += 1;
                    }
                    let _ = writeln!(
                        contents,
                        " {host_what}; title {}",
                        if title.is_some() {
                            "read"
                        } else {
                            "unreadable"
                        }
                    );
                    if let Some(title) = title {
                        let _ = writeln!(contents, "    title{}", data_words(title));
                    }
                    if let Some(ours) = ours {
                        let _ = writeln!(contents, "    host {}", data_words(ours));
                    }
                }
            }
        }
    }
    // SAFETY: mapped above.
    unsafe { raw_bytes.buffer.Unmap(0, None) };
    let draws = mine.len();
    tracing::debug!(
        frame,
        draws,
        views,
        host_not_read = unread,
        title_unreadable = untitled,
        differ,
        no_room = full,
        "draw bytes (VELO_DUMP_DRAW_BYTES): draws and views recorded, views whose host bytes could not be read, \
         whose title bytes could not, and whose two copies differ"
    );
    let Ok(mut file) = std::fs::File::create(folder.join(format!("frame-{frame}-bytes.txt")))
    else {
        return;
    };
    let _ = writeln!(
        file,
        "draw bytes (VELO_DUMP_DRAW_BYTES): per draw (its line in frame-{frame}-ops.txt), the first bytes of each \
         buffer its program reads: title memory when the draw was recorded, the host copy read back on the draw's \
         list before it; words are 32-bit little-endian. The host copy is the one the layer's lookup gives now: a \
         host slot made earlier from another copy, or left null, is not seen here. A `slot@` line says what the host's \
         view heap slot at an index the title's words give holds when the draw is recorded (NULL: no resource, reads \
         zeros); slots waiting for a texture's host copy are made later, at submission\n{draws} draws, {views} views, {unread} host not read, \
         {untitled} title unreadable, {differ} differ, {full} not read for want of room"
    );
    let _ = file.write_all(contents.as_bytes());
}

/// The grid [`probe_cells`] reads: cells across and down. Cell `i` is the
/// pixel at ((2 (i mod 8) + 1) width / 16, (2 (i / 8) + 1) height / 12).
#[cfg(feature = "diagnostics")]
const CELLS: (u32, u32) = (8, 6);
/// Pixels the readback buffer of [`probe_cells`] holds (512 bytes each).
#[cfg(feature = "diagnostics")]
const CELL_SLOTS: u64 = 1 << 20;

/// What the draws of the dumped frames did to a grid of pixels of their
/// first target.
#[cfg(feature = "diagnostics")]
struct Cells {
    buffer: ID3D12Resource,
    /// Slots handed out.
    next: u64,
    /// Per draw: frame, its line in the frame's operations, the target,
    /// the grid's first slot before the draw and after it.
    draws: Vec<(u64, u64, usize, u64, u64)>,
    /// Draws not read for want of slots.
    full: u64,
}

#[cfg(feature = "diagnostics")]
static CELL_READS: std::sync::Mutex<Option<Cells>> = std::sync::Mutex::new(None);

/// With `VELO_DUMP_TARGETS`, in a listed frame: records copies of a grid
/// of pixels of `texture` (a bound render target of 8-bit colour, level 0)
/// into the readback buffer, and gives the grid's first slot. Called before
/// and after a draw, the two say which of the grid's pixels the draw
/// changed ([`cells_of_draw`]): the draw that put something where nothing
/// should be is then named in `frame-<n>-cells.txt`.
#[cfg(feature = "diagnostics")]
pub(crate) fn probe_cells(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<u64> {
    if !dumped(queue::presented() + 1) {
        return None;
    }
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    if !matches!(d.Format.0, 27..=29 | 87 | 90 | 91)
        || d.SampleDesc.Count != 1
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.Width < 64
        || d.Height < 64
    {
        return None;
    }
    let n = u64::from(CELLS.0 * CELLS.1);
    let (buffer, base) = {
        let mut cells = CELL_READS.lock().unwrap_or_else(|error| error.into_inner());
        if cells.is_none() {
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: SLOT * CELL_SLOTS,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            unsafe {
                crate::host::host()?
                    .device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &descriptor,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut buffer,
                    )
                    .ok()?;
            }
            hostmem::committed(Pool::Diagnostics, &heap, buffer.as_ref()?);
            *cells = Some(Cells {
                buffer: buffer?,
                next: 0,
                draws: Vec::new(),
                full: 0,
            });
        }
        let cells = cells.as_mut()?;
        if cells.next + n > CELL_SLOTS {
            cells.full += 1;
            return None;
        }
        cells.next += n;
        (cells.buffer.clone(), cells.next - n)
    };
    const RENDER_TARGET: u32 = 0x4;
    // The target is bound, so in the render target layout.
    let [read, back] = crate::barriers::read_first(texture, RENDER_TARGET, false)?;
    // SAFETY: an open list; locations naming live resources.
    unsafe {
        crate::barriers::record_textures(list, &[read]);
        for index in 0..CELLS.0 * CELLS.1 {
            let (x, y) = (
                (2 * (index % CELLS.0) + 1) * d.Width as u32 / (2 * CELLS.0),
                (2 * (index / CELLS.0) + 1) * d.Height / (2 * CELLS.1),
            );
            let destination = D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: SLOT * (base + u64::from(index)),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: d.Format,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let origin = D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let pixel = D3D12_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + 1,
                bottom: y + 1,
                back: 1,
            };
            list.CopyTextureRegion(&destination, 0, 0, 0, &origin, Some(&pixel));
        }
        crate::barriers::record_textures(list, &[back]);
    }
    Some(base)
}

/// Notes a draw (line `op` of the frame's operations) into `target` whose
/// grid was read into the slots from `before` and, after it, from `after`.
#[cfg(feature = "diagnostics")]
pub(crate) fn cells_of_draw(operation: u64, target: usize, earlier: u64, later: u64) {
    let window = queue::presented() + 1;
    let frame = recorded(window).unwrap_or(window);
    if let Some(cells) = CELL_READS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_mut()
    {
        cells.draws.push((frame, operation, target, earlier, later));
    }
}

/// At the present of frame `frame`, every submission having run: writes
/// `frame-<n>-cells.txt`, one line per draw that changed a pixel of the
/// grid (its line in `frame-<n>-ops.txt`, the target, each changed cell as
/// `cell:before>after`, bytes in memory order).
#[cfg(feature = "diagnostics")]
fn dump_cells(frame: u64) {
    use std::io::Write;
    let mut lock_guard = CELL_READS.lock().unwrap_or_else(|error| error.into_inner());
    let (Some(cells), Some(folder)) = (lock_guard.as_mut(), folder()) else {
        return;
    };
    let (mine, later): (Vec<_>, Vec<_>) = cells
        .draws
        .drain(..)
        .partition(|this_draw| this_draw.0 <= frame);
    cells.draws = later;
    let full = mem::take(&mut cells.full);
    let consumed = cells.next;
    if cells.draws.is_empty() {
        cells.next = 0;
    }
    if mine.is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::File::create(folder.join(format!("frame-{frame}-cells.txt")))
    else {
        return;
    };
    let mut payload = ptr::null_mut();
    // SAFETY: the copies finished; the mapping spans the slots handed out.
    unsafe {
        if cells.buffer.Map(0, None, Some(&mut payload)).is_err() {
            return;
        }
        let raw_bytes = slice::from_raw_parts(payload.cast::<u8>(), (SLOT * consumed) as usize);
        let location = |slot: u64| {
            let o = (SLOT * slot) as usize;
            u32::from_be_bytes([
                raw_bytes[o],
                raw_bytes[o + 1],
                raw_bytes[o + 2],
                raw_bytes[o + 3],
            ])
        };
        let _ = writeln!(
            file,
            "grid {}x{} of each draw's first target; {} draws read, {} not for want of slots",
            CELLS.0,
            CELLS.1,
            mine.len(),
            full
        );
        for &(_, operation, target, earlier, after) in &mine {
            let modified: Vec<String> = (0..u64::from(CELLS.0 * CELLS.1))
                .filter(|&index| location(earlier + index) != location(after + index))
                .map(|index| {
                    format!(
                        "{index}:{:08x}>{:08x}",
                        location(earlier + index),
                        location(after + index)
                    )
                })
                .collect();
            if !modified.is_empty() {
                let _ = writeln!(file, "{operation} {target:#x} {}", modified.join(" "));
            }
        }
        cells.buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
fn dump_one(
    host: &crate::host::Host,
    duplicate: &crate::resource::HostTexture,
    frame: u64,
    number: usize,
    resource: crate::object::This,
    d: &D3D12_RESOURCE_DESC,
) {
    let Ok(list) = host.new_list() else { return };
    let texture = &duplicate.texture;
    // Every submission has run: the texture is in the layouts they left,
    // and the dump's list takes it to where a copy reads it and back.
    let (there, back) = crate::barriers::bracket(duplicate, crate::barriers::ACCESS_COPY_SOURCE);
    let read = {
        crate::barriers::record_textures7(&list.list7, &there);
        let read = read_back(&host.device, &list.list, texture);
        // The stencil plane of a depth-stencil target, which the title's
        // lighting reads (material class in the low bits; 0x08 "inside a
        // room", which the lamps of a room are multiplied by): the plane
        // after the depth plane of a one-level, one-slice texture.
        let stencil = (matches!(d.Format.0, 19..=22 | 44..=47)
            && d.MipLevels == 1
            && d.DepthOrArraySize == 1)
            .then(|| read_back_of(&host.device, &list.list, texture, 1))
            .flatten();
        crate::barriers::record_textures7(&list.list7, &back);
        (read, stencil)
    };
    let (read, stencil) = read;
    list.close();
    host.execute(&[&list]);
    if let Some((buffer, footprint)) = stencil {
        stencil_values(&buffer, &footprint, frame, resource);
    }
    let Some((buffer, footprint)) = read else {
        return;
    };
    let f = footprint.Footprint;
    let mut payload = ptr::null_mut();
    // SAFETY: the copy finished; the mapping spans the footprint's rows.
    unsafe {
        if buffer.Map(0, None, Some(&mut payload)).is_err() {
            return;
        }
        let pitch = f.RowPitch as usize;
        let table_rows = slice::from_raw_parts(payload.cast::<u8>(), pitch * f.Height as usize);
        // A 24-bit depth plane comes back as 32-bit words: which depth values
        // (low 24 bits) and which top bytes it holds, the most common first.
        if matches!(d.Format.0, 44..=47) {
            let mut depths = std::collections::HashMap::<u32, u32>::new();
            let mut tops = std::collections::HashMap::<u32, u32>::new();
            for index in 0..f.Height as usize {
                for this_index in 0..f.Width as usize {
                    let location = index * pitch + this_index * 4;
                    let w = u32::from_le_bytes(
                        table_rows[location..location + 4]
                            .try_into()
                            .unwrap_or([0; 4]),
                    );
                    *depths.entry(w & 0xff_ffff).or_default() += 1;
                    *tops.entry(w >> 24).or_default() += 1;
                }
            }
            let most = |hash_map: std::collections::HashMap<u32, u32>| {
                let mut v: Vec<(u32, u32)> = hash_map.into_iter().collect();
                v.sort_by_key(|item| std::cmp::Reverse(item.1));
                (v.len(), v.into_iter().take(12).collect::<Vec<_>>())
            };
            tracing::debug!(?resource, depths = ?most(depths), top_bytes = ?most(tops), "capture: a 24-bit depth plane's values (value, texels)");
        }
        if let Some(rgba) = to_rgba(
            f.Format.0 as u32,
            f.Width as usize,
            f.Height as usize,
            pitch,
            table_rows,
        ) {
            let name = format!(
                "frame-{frame}-{number:02}-{resource:?}-{}x{}-f{}",
                d.Width, d.Height, d.Format.0
            );
            save_as(&name, f.Width, f.Height, f.Width as usize * 4, false, &rgba);
        } else {
            tracing::debug!(
                format = f.Format.0,
                ?resource,
                "capture: a target not dumped, for its format"
            );
        }
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
/// Logs which values a stencil plane read back by [`read_back_of`] holds
/// (the most common first), how many texels have each of its bits, and the
/// box of the texels with bit 3 (0x08).
fn stencil_values(
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    frame: u64,
    resource: crate::object::This,
) {
    let f = footprint.Footprint;
    let (w, h, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    let mut payload = ptr::null_mut();
    // SAFETY: the copy finished; the mapping spans the footprint's rows of
    // one byte a texel, the last row without its padding.
    unsafe {
        if h == 0 || w == 0 || buffer.Map(0, None, Some(&mut payload)).is_err() {
            return;
        }
        let table_rows = slice::from_raw_parts(payload.cast::<u8>(), pitch * (h - 1) + w);
        let mut values = [0u32; 256];
        let mut bits = [0u32; 8];
        // Left, top, right, bottom of the texels with bit 3.
        let mut inside = [u32::MAX, u32::MAX, 0, 0];
        for index in 0..h {
            for (x, &v) in table_rows[index * pitch..index * pitch + w]
                .iter()
                .enumerate()
            {
                values[usize::from(v)] += 1;
                for (bit, total) in bits.iter_mut().enumerate() {
                    *total += u32::from(v >> bit & 1);
                }
                if v & 8 != 0 {
                    inside = [
                        inside[0].min(x as u32),
                        inside[1].min(index as u32),
                        inside[2].max(x as u32),
                        inside[3].max(index as u32),
                    ];
                }
            }
        }
        let mut most: Vec<(usize, u32)> = values
            .iter()
            .copied()
            .enumerate()
            .filter(|item| item.1 != 0)
            .collect();
        most.sort_by_key(|this_most| std::cmp::Reverse(this_most.1));
        most.truncate(16);
        tracing::debug!(
            frame,
            ?resource,
            width = w,
            height = h,
            values = ?most,
            texels_with_bit = ?bits,
            bit3_box = ?inside,
            "capture: a stencil plane's values (value, texels)"
        );
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
fn half(number: u16) -> f32 {
    let (sign, exp, man) = (
        (number >> 15) as u32,
        ((number >> 10) & 0x1f) as i32,
        (number & 0x3ff) as f32,
    );
    let v = match exp {
        0 => man * 2f32.powi(-24),
        31 if man == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        this_exp => (1.0 + man / 1024.0) * 2f32.powi(this_exp - 15),
    };
    if sign == 1 { -v } else { v }
}

#[cfg(feature = "diagnostics")]
/// A float packed in `bits` with a 5-bit exponent and `man` mantissa bits
/// (the 11- and 10-bit floats of R11G11B10).
fn small_float(bit_pattern: u32, man: u32) -> f32 {
    let (exp, m) = (
        (bit_pattern >> man) & 0x1f,
        (bit_pattern & ((1 << man) - 1)) as f32,
    );
    match exp {
        0 => m / (1 << man) as f32 * 2f32.powi(-14),
        31 if m == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        this_exp => (1.0 + m / (1 << man) as f32) * 2f32.powi(this_exp as i32 - 15),
    }
}

#[cfg(feature = "diagnostics")]
/// Rows of a host format as 8-bit RGBA: 8-bit color as is, everything else
/// as channel values scaled so the largest finite one is white (single
/// channels: lowest black, highest white, as grey). `None` for formats not
/// handled.
fn to_rgba(format: u32, w: usize, h: usize, pitch: usize, table_rows: &[u8]) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(w * h * 4);
    let px = |x: usize, y: usize, number: usize| &table_rows[y * pitch + x * number..][..number];
    let u16_at = |raw_bytes: &[u8], number: usize| {
        u16::from_le_bytes([raw_bytes[2 * number], raw_bytes[2 * number + 1]])
    };
    let u32_at = |raw_bytes: &[u8], number: usize| {
        u32::from_le_bytes(
            raw_bytes[4 * number..4 * number + 4]
                .try_into()
                .unwrap_or([0; 4]),
        )
    };
    // Channel values as floats, then scaled.
    type Decode = Box<dyn Fn(&[u8]) -> [f32; 3]>;
    let (n, decode): (usize, Decode) = match format {
        27..=32 => {
            for index in 0..h {
                for this_index in 0..w {
                    let px_result = px(this_index, index, 4);
                    output.extend([px_result[0], px_result[1], px_result[2], 255]);
                }
            }
            return Some(output);
        }
        // B8G8R8A8 and B8G8R8X8 (89 is R10G10B10_XR_BIAS_A2, below).
        87 | 88 | 90..=93 => {
            for index in 0..h {
                for this_index in 0..w {
                    let px_result = px(this_index, index, 4);
                    output.extend([px_result[2], px_result[1], px_result[0], 255]);
                }
            }
            return Some(output);
        }
        23..=25 | 89 => (
            4,
            Box::new(move |b| {
                let u32_at_result = u32_at(b, 0);
                [
                    (u32_at_result & 0x3ff) as f32,
                    (u32_at_result >> 10 & 0x3ff) as f32,
                    (u32_at_result >> 20 & 0x3ff) as f32,
                ]
            }),
        ),
        26 => (
            4,
            Box::new(move |b| {
                let u32_at_result = u32_at(b, 0);
                [
                    small_float(u32_at_result & 0x7ff, 6),
                    small_float(u32_at_result >> 11 & 0x7ff, 6),
                    small_float(u32_at_result >> 22, 5),
                ]
            }),
        ),
        9..=10 => (
            8,
            Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), half(u16_at(b, 2))]),
        ),
        11..=14 => (
            8,
            Box::new(move |b| [0, 1, 2].map(|item| f32::from(u16_at(b, item)))),
        ),
        33..=34 => (
            4,
            Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), 0.0]),
        ),
        1..=2 => (
            16,
            Box::new(move |b| [0, 1, 2].map(|item| f32::from_bits(u32_at(b, item)))),
        ),
        15..=16 => (
            8,
            Box::new(move |b| {
                [
                    f32::from_bits(u32_at(b, 0)),
                    f32::from_bits(u32_at(b, 1)),
                    0.0,
                ]
            }),
        ),
        35..=38 => (
            4,
            Box::new(move |b| [f32::from(u16_at(b, 0)), f32::from(u16_at(b, 1)), 0.0]),
        ),
        48..=52 => (
            2,
            Box::new(move |b| [f32::from(b[0]), f32::from(b[1]), 0.0]),
        ),
        // Single channels (and depth planes): shown as grey.
        39..=43 => (4, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        19..=22 => (8, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        44..=47 => (4, Box::new(move |b| [(u32_at(b, 0) & 0xff_ffff) as f32; 3])),
        53..=54 => (2, Box::new(move |b| [half(u16_at(b, 0)); 3])),
        55..=59 => (2, Box::new(move |b| [f32::from(u16_at(b, 0)); 3])),
        60..=65 => (1, Box::new(move |b| [f32::from(b[0]); 3])),
        _ => return None,
    };
    let values: Vec<[f32; 3]> = (0..h)
        .flat_map(|index| (0..w).map(move |this_index| (this_index, index)))
        .map(|(x, y)| decode(px(x, y, n)))
        .collect();
    let grey = matches!(format, 19..=22 | 39..=47 | 53..=65);
    let finite = values
        .iter()
        .flatten()
        .copied()
        .filter(|item| item.is_finite());
    let (low, high) = if grey {
        finite.fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)))
    } else {
        (0.0, finite.fold(0.0f32, f32::max))
    };
    let span = (high - low).max(1e-20);
    // How much of the target holds anything: a lit scene and one bright
    // lamp on black have the same highest value.
    let above = values
        .iter()
        .filter(|value| {
            value
                .iter()
                .any(|this_value| this_value.is_finite() && *this_value > low)
        })
        .count();
    let nonzero_percent = above as f32 * 100.0 / values.len().max(1) as f32;
    // Texels with a channel that is no number, and with an infinite one:
    // the range and the share above leave them out, and the picture shows
    // them white.
    let share = |of: fn(&f32) -> bool| {
        values.iter().filter(|value| value.iter().any(of)).count() as f32 * 100.0
            / values.len().max(1) as f32
    };
    let (nan_percent, infinite_percent) = (share(|c| c.is_nan()), share(|c| c.is_infinite()));
    tracing::debug!(
        format,
        low,
        high,
        nonzero_percent,
        nan_percent,
        infinite_percent,
        "capture: a target's values"
    );
    // Small float colour targets (the 1x1 luminance and exposure targets):
    // every texel's four channels as numbers. The picture has no alpha and
    // eight bits a channel.
    if matches!(format, 1..=2 | 9..=10) && w * h <= 16 {
        for y in 0..h {
            for x in 0..w {
                let px_result = px(x, y, n);
                let texel: [f32; 4] = if n == 16 {
                    [0, 1, 2, 3].map(|item| f32::from_bits(u32_at(px_result, item)))
                } else {
                    [0, 1, 2, 3].map(|item| half(u16_at(px_result, item)))
                };
                tracing::debug!(format, x, y, ?texel, "capture: a target's texel");
            }
        }
    }
    // R32_UINT targets hold packed light (the title reads them back as
    // R9G9B9E5): as floats their low, high and share above the lowest say
    // nothing. How many texels hold any bit, and the highest channel value
    // of the packed reading.
    if format == 42 {
        let (mut set, mut packed_high) = (0usize, 0f32);
        for index in 0..h {
            for this_index in 0..w {
                let u32_at_result = u32_at(px(this_index, index, 4), 0);
                set += usize::from(u32_at_result != 0);
                let factor = 2f32.powi((u32_at_result >> 27) as i32 - 24);
                for item in 0..3 {
                    packed_high =
                        packed_high.max((u32_at_result >> (9 * item) & 0x1ff) as f32 * factor);
                }
            }
        }
        let nonzero_bits_percent = set as f32 * 100.0 / (w * h).max(1) as f32;
        tracing::debug!(
            format,
            nonzero_bits_percent,
            packed_high,
            "capture: a target's values as packed light"
        );
        // The same words as plain numbers, by class. Tables of indices and
        // masks say nothing as floats or as packed light: in the title's
        // shadow-mask table 0 is a block in full shadow, a word up to 255
        // one value for the block, above that a block of the atlas, and all
        // ones a texel never written.
        let mut classes = [0usize; 6];
        let mut highest_below_ones = 0u32;
        for index in 0..h {
            for this_index in 0..w {
                let u32_at_result = u32_at(px(this_index, index, 4), 0);
                classes[match u32_at_result {
                    0 => 0,
                    1..=15 => 1,
                    16..=255 => 2,
                    256..=0x00ff_ffff => 3,
                    u32::MAX => 5,
                    _ => 4,
                }] += 1;
                if u32_at_result != u32::MAX {
                    highest_below_ones = highest_below_ones.max(u32_at_result);
                }
            }
        }
        tracing::debug!(
            format,
            width = w,
            height = h,
            zero = classes[0],
            one_to_15 = classes[1],
            to_255 = classes[2],
            to_24_bits = classes[3],
            larger = classes[4],
            all_ones = classes[5],
            highest_below_ones,
            "capture: a target's values as words"
        );
    }
    // Float colours (scene light) go through a cube root: scaled linearly,
    // a night scene under one lamp of 50 units came out all black.
    let curved = matches!(format, 1..=2 | 9..=10 | 26);
    for value in values {
        // What is no number is shown in a colour no scaled value takes
        // beside its neighbours: magenta for a texel with a NaN, cyan for
        // one with an infinity.
        if value.iter().any(|this_value| this_value.is_nan()) {
            output.extend([255, 0, 255, 255]);
            continue;
        }
        if value.iter().any(|this_value| this_value.is_infinite()) {
            output.extend([0, 255, 255, 255]);
            continue;
        }
        let map_result = value.map(|this_value| {
            let clamp_result = ((this_value - low) / span).clamp(0.0, 1.0);
            ((if curved {
                clamp_result.cbrt()
            } else {
                clamp_result
            }) * 255.0) as u8
        });
        output.extend([map_result[0], map_result[1], map_result[2], 255]);
    }
    Some(output)
}

#[cfg(feature = "diagnostics")]
/// Pixels per side of the grid [`probe`] reads.
const GRID: u32 = 4;
#[cfg(feature = "diagnostics")]
/// Bytes between the grid's pixels in the readback buffer (placement
/// alignment).
const SLOT: u64 = 512;

#[cfg(feature = "diagnostics")]
/// Records copies of a grid of pixels of `texture` (8-bit color, in the
/// copy-source state) into a readback buffer, to tell black frames.
pub(crate) fn probe(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<ID3D12Resource> {
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    if !matches!(d.Format.0, 27..=29 | 87 | 90 | 91) {
        return None;
    }
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: SLOT * u64::from(GRID * GRID),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        hostmem::committed(Pool::Diagnostics, &heap, &buffer);
        for index in 0..GRID * GRID {
            let (x, y) = (
                (2 * (index % GRID) + 1) * d.Width as u32 / (2 * GRID),
                (2 * (index / GRID) + 1) * d.Height / (2 * GRID),
            );
            let destination = D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: SLOT * u64::from(index),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: d.Format,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let origin = D3D12_TEXTURE_COPY_LOCATION {
                pResource: mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let pixel = D3D12_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + 1,
                bottom: y + 1,
                back: 1,
            };
            list.CopyTextureRegion(&destination, 0, 0, 0, &origin, Some(&pixel));
        }
        Some(buffer)
    }
}

#[cfg(feature = "diagnostics")]
/// Whether every pixel [`probe`] read is (near) black.
pub(crate) fn black(buffer: &ID3D12Resource) -> bool {
    let mut payload = ptr::null_mut();
    // SAFETY: the copies finished (every submission is waited for).
    unsafe {
        if buffer.Map(0, None, Some(&mut payload)).is_err() {
            return false;
        }
        let raw_bytes = slice::from_raw_parts(
            payload.cast::<u8>(),
            (SLOT * u64::from(GRID * GRID)) as usize,
        );
        let level = raw_bytes
            .chunks(SLOT as usize)
            .flat_map(|pixel| pixel[..3].iter().copied())
            .max()
            .unwrap_or(0);
        buffer.Unmap(0, None);
        let mut levels = LEVELS.lock().unwrap_or_else(|error| error.into_inner());
        if levels.len() == 12 {
            levels.pop_front();
        }
        levels.push_back(level);
        level < 8
    }
}

#[cfg(feature = "diagnostics")]
/// The brightest probed channel of the last frames, oldest first: a fade
/// darkens over several, a glitch drops at once.
static LEVELS: std::sync::Mutex<std::collections::VecDeque<u8>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

#[cfg(feature = "diagnostics")]
pub(crate) fn recent_levels() -> Vec<u8> {
    let levels = LEVELS.lock().unwrap_or_else(|error| error.into_inner());
    levels.iter().copied().collect()
}
