//! The console's audio decoder (`xapu.dll`): Opus packets in, float PCM out,
//! and its sample-rate converter (Opus decoded then converted, or float PCM
//! converted), driven by a pitch that ramps toward a target.
//!
//! A title connects once for one kind of processing, gets a block of memory
//! for its packets and output, and then queues per-stream commands
//! (activate, process, reset, deactivate) and dequeues one result per
//! command. We decode each command when it is queued, so its result is ready
//! at once; the order of results is the order of commands.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use super::audio::telemetry::OPUS_BLOCKED;
use super::audio::telemetry::OPUS_PENDING;
use std::alloc::Layout;
use std::collections::VecDeque;
use std::env;
use std::ffi::c_void;
use std::mem;
use std::ops::RangeInclusive;
use std::ptr;
use std::slice;
use std::sync::MutexGuard;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};

pub(super) mod workers;

use workers::{Pool, Workers};

fn parse_opt_toggle(contents: Option<&str>) -> Option<bool> {
    let trim_result = contents?.trim();
    if trim_result.is_empty() {
        return None;
    }
    if trim_result == "1"
        || trim_result.eq_ignore_ascii_case("true")
        || trim_result.eq_ignore_ascii_case("on")
        || trim_result.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if trim_result == "0"
        || trim_result.eq_ignore_ascii_case("false")
        || trim_result.eq_ignore_ascii_case("off")
        || trim_result.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

/// Explicit async offload override. When unset, `VELO_ASYNC_OPUS` applies.
fn apu_ahead_override() -> Option<bool> {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| parse_opt_toggle(env::var("VELO_APU_AHEAD").ok().as_deref()))
}

/// Runtime toggle for offloading `PROCESS` commands onto the async Opus
/// pool (`VELO_APU_AHEAD=1|0` overrides; otherwise `VELO_ASYNC_OPUS=0` forces
/// synchronous decode on the caller thread).
fn async_opus_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let ahead = apu_ahead_override();
        let on = if let Some(this_ahead) = ahead {
            this_ahead
        } else {
            !matches!(
                std::env::var("VELO_ASYNC_OPUS")
                    .ok()
                    .map(|v| v.trim().to_ascii_lowercase())
                    .as_deref(),
                Some("0" | "false" | "off" | "no")
            )
        };
        tracing::info!(
            async_opus = on,
            apu_ahead = ?ahead,
            "audio decoder: async Opus worker pool (VELO_APU_AHEAD / VELO_ASYNC_OPUS)"
        );
        on
    })
}

struct OpusJob {
    conn: usize,
    stream_idx: usize,
    stream: Arc<Mutex<Stream>>,
    id: CommandId,
    command: Process,
    options: u32,
    process: u32,
    chunk: usize,
}

// SAFETY: `XApuDisconnect` drains `total_in_flight == 0` before releasing
// `Connection` and its memory; raw pointers in `command` stay valid until then.
unsafe impl Send for OpusJob {}

fn opus_pool() -> &'static Workers<OpusJob> {
    static POOL: OnceLock<Workers<OpusJob>> = OnceLock::new();
    POOL.get_or_init(|| Workers::new(Pool::Apu, run_opus_job))
}

fn run_opus_job(task: OpusJob) {
    let mut result = ApuResult {
        id: task.id,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: ptr::null(),
    };
    {
        let mut this_stream = task
            .stream
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        match &mut *this_stream {
            Stream {
                decoder: Some(this_decoder),
                converter: None,
                pcm,
            } => {
                process(this_decoder, pcm, task.options, &task.command, &mut result);
            }
            this_this_stream => {
                this_this_stream.convert(task.options, task.chunk, &task.command, &mut result)
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    opus_log(
        task.conn as *const Connection,
        task.stream_idx,
        Some(result.frames),
    );
    report(&task.id, task.process, &result);
    // SAFETY: `XApuDisconnect` waits for `total_in_flight == 0` before freeing `Connection`.
    let connection = unsafe { &*(task.conn as *const Connection) };
    let mut current_state = lock(connection);
    current_state.results.push_back(result);
    if task.id.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: this job still owns its in-flight slot.
        unsafe { SetEvent(connection.event) };
    }
    current_state.in_flight[task.stream_idx] -= 1;
    current_state.total_in_flight -= 1;
    if current_state.in_flight[task.stream_idx] == 0 || current_state.total_in_flight == 0 {
        connection.done_cv.notify_all();
    }
}

/// Runtime toggle for native SIMD C `libopus` (`VELO_NATIVE_OPUS=0` falls back
/// to pure-Rust `opus-pure` for clean A/B benchmarking).
#[cfg(native_opus)]
fn use_native_opus() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !matches!(
            std::env::var("VELO_NATIVE_OPUS")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        );
        tracing::info!(native_opus = on, "audio decoder: Opus backend selected");
        on
    })
}

#[cfg(native_opus)]
mod native_opus {
    use std::ffi::c_void;
    use std::ptr;

    const OPUS_OK: i32 = 0;
    const OPUS_RESET_STATE: i32 = 4028;

    unsafe extern "C" {
        fn opus_decoder_create(fs: i32, channels: i32, error: *mut i32) -> *mut c_void;
        fn opus_decoder_destroy(st: *mut c_void);
        fn opus_decode_float(
            st: *mut c_void,
            data: *const u8,
            len: i32,
            pcm: *mut f32,
            frame_size: i32,
            decode_fec: i32,
        ) -> i32;
        fn opus_decoder_ctl(st: *mut c_void, request: i32, ...) -> i32;
    }

    pub struct NativeOpusDecoder {
        raw: *mut c_void,
        channels: usize,
    }

    // SAFETY: each libopus decoder state is self-contained and only accessed
    // under the owning `Connection::state` mutex.
    unsafe impl Send for NativeOpusDecoder {}

    impl NativeOpusDecoder {
        pub fn new(sample_rate: i32, channels: usize) -> Result<Self, i32> {
            let mut error = 0i32;
            // SAFETY: libopus allocates an independent decoder state.
            let raw_value =
                unsafe { opus_decoder_create(sample_rate, channels as i32, &mut error) };
            if raw_value.is_null() || error != OPUS_OK {
                if !raw_value.is_null() {
                    unsafe { opus_decoder_destroy(raw_value) };
                }
                return Err(error);
            }
            Ok(Self {
                raw: raw_value,
                channels,
            })
        }

        #[inline]
        pub fn channels(&self) -> usize {
            self.channels
        }

        #[inline]
        pub fn decode(
            &mut self,
            packet: &[u8],
            maximum_frames: usize,
            pcm: &mut [f32],
        ) -> Result<usize, i32> {
            debug_assert!(pcm.len() >= maximum_frames * self.channels);
            let (pointer, length) = if packet.is_empty() {
                (ptr::null(), 0)
            } else {
                (packet.as_ptr(), packet.len() as i32)
            };
            // SAFETY: `self.raw` is valid; `pcm` holds at least `max_frames * channels` f32s.
            let opus_decode_float_result = unsafe {
                opus_decode_float(
                    self.raw,
                    pointer,
                    length,
                    pcm.as_mut_ptr(),
                    maximum_frames as i32,
                    0,
                )
            };
            if opus_decode_float_result < 0 {
                Err(opus_decode_float_result)
            } else {
                Ok(opus_decode_float_result as usize)
            }
        }

        pub fn reset_state(&mut self) -> Result<(), i32> {
            // SAFETY: `OPUS_RESET_STATE` takes no varargs.
            let opus_decoder_ctl_result = unsafe { opus_decoder_ctl(self.raw, OPUS_RESET_STATE) };
            if opus_decoder_ctl_result == OPUS_OK {
                Ok(())
            } else {
                Err(opus_decoder_ctl_result)
            }
        }
    }

    impl Drop for NativeOpusDecoder {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                // SAFETY: created by `opus_decoder_create`.
                unsafe { opus_decoder_destroy(self.raw) };
            }
        }
    }
}

enum OpusDecoder {
    #[cfg(native_opus)]
    Native(native_opus::NativeOpusDecoder),
    Pure(Box<opus_pure::OpusDecoder>),
}

const _: () = assert!(mem::size_of::<OpusDecoder>() <= 24);

impl OpusDecoder {
    fn new(sample_rate: i32, channels: usize) -> Result<Self, ()> {
        #[cfg(native_opus)]
        if use_native_opus() {
            return native_opus::NativeOpusDecoder::new(sample_rate, channels)
                .map(Self::Native)
                .map_err(|_| ());
        }
        opus_pure::OpusDecoder::new(sample_rate, channels)
            .map(|opus_decoder| Self::Pure(Box::new(opus_decoder)))
            .map_err(|_| ())
    }

    #[inline]
    fn channels(&self) -> usize {
        match self {
            #[cfg(native_opus)]
            Self::Native(native) => native.channels(),
            Self::Pure(pure) => pure.channels(),
        }
    }

    #[inline]
    fn decode(
        &mut self,
        packet: &[u8],
        maximum_frames: usize,
        pcm: &mut [f32],
    ) -> Result<usize, ()> {
        match self {
            #[cfg(native_opus)]
            Self::Native(native) => native.decode(packet, maximum_frames, pcm).map_err(|_| ()),
            Self::Pure(pure) => pure.decode(packet, maximum_frames, pcm).map_err(|_| ()),
        }
    }

    fn reset_state(&mut self) -> Result<(), ()> {
        match self {
            #[cfg(native_opus)]
            Self::Native(native) => native.reset_state().map_err(|_| ()),
            Self::Pure(pure) => pure.reset_state().map_err(|_| ()),
        }
    }
}

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOTIMPL: HRESULT = 0x8000_4001_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const QUEUE_FULL: HRESULT = 0x8AC8_1000_u32 as i32;
/// No result yet, which titles poll for.
pub(crate) const PENDING_RESULTS: HRESULT = 0x8AC8_1001_u32 as i32;
const INVALID_COMMAND: HRESULT = 0x8AC8_1002_u32 as i32;
const INVALID_STREAM: HRESULT = 0x8AC8_1003_u32 as i32;
const ALREADY_ACTIVE: HRESULT = 0x8AC8_1005_u32 as i32;
const BAD_PACKET: HRESULT = 0x8AC8_1008_u32 as i32;

/// Processing kinds (`XApuProcessType`).
const DECODE_OPUS: u32 = 1;
const DECODE_CONVERT_OPUS: u32 = 2;
const CONVERT_PCM: u32 = 3;

const ACTIVATE: u32 = 1;
const DEACTIVATE: u32 = 2;
const PROCESS: u32 = 3;
const NOTIFY: u32 = 4;
const RESET: u32 = 5;

/// Command options: signal the connection's event when the result is ready;
/// give out converted frames without waiting for a whole output; (with a
/// reset) reset the decoder only.
const SIGNAL: u32 = 1;
const FLUSH: u32 = 2;
const RESET_DECODER: u32 = 4;
/// Connect options.
const DEINTERLEAVED_INPUT: u32 = 2;
const DEINTERLEAVED_OUTPUT: u32 = 4;
const RESULT_EVENT: u32 = 8;

/// The longest Opus packet duration at 48 kHz (120 ms).
const MAX_FRAMES: usize = 5760;

#[repr(C)]
pub struct ConnectInput {
    process: u32,
    streams: u32,
    commands_per_stream: u32,
    memory: u32,
    frames_per_output: u32,
    options: u32,
}

#[repr(C)]
pub struct ConnectOutput {
    memory: *mut c_void,
    result_event: HANDLE,
}

/// What every command starts with, and what its result echoes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct CommandId {
    kind: u32,
    stream: u32,
    sequence: u32,
    options: u32,
    context: u64,
}

#[repr(C, packed)]
struct Activate {
    id: CommandId,
    channels: u32,
    init_length: u32,
    init: *const c_void,
    start_pitch: f32,
    processing_length: u32,
    processing: *mut c_void,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Process {
    id: CommandId,
    pitch_ramp: f32,
    target_pitch: f32,
    first_frame: u32,
    frame_count: u32,
    input_length: u32,
    input: *const u8,
    output_length: u32,
    output: *mut u8,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct ApuResult {
    id: CommandId,
    state: u32,
    state_data: u64,
    usec: u64,
    error: HRESULT,
    frames: u32,
    output_length: u32,
    output: *mut u8,
    pitch: f32,
    input_length: u32,
    input: *const u8,
}

// SAFETY: the raw pointers are title addresses carried through, never
// dereferenced after the result is made.
unsafe impl Send for ApuResult {}

pub struct Connection {
    memory: *mut u8,
    layout: Layout,
    event: HANDLE,
    options: u32,
    per_stream: u32,
    /// `XApuProcessType`, and the frames of each converted output.
    process: u32,
    chunk: usize,
    state: Mutex<State>,
    done_cv: Condvar,
}

struct State {
    streams: Vec<Option<Arc<Mutex<Stream>>>>,
    /// Results not yet dequeued, per stream (includes in-flight async commands).
    queued: Vec<u32>,
    /// Async `PROCESS` commands currently running or queued on workers, per stream.
    in_flight: Vec<u32>,
    total_in_flight: u32,
    results: VecDeque<ApuResult>,
    commands: u32,
    dequeued: u32,
}

fn lock(connection: &Connection) -> MutexGuard<'_, State> {
    connection
        .state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

pub extern "system" fn XApuConnect(
    input: *const ConnectInput,
    output: *mut ConnectOutput,
    raw_handle: *mut *mut Connection,
) -> HRESULT {
    if input.is_null() || output.is_null() || raw_handle.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    let input = unsafe { &*input };
    if !(1..=500).contains(&input.streams)
        || !(1..=16).contains(&input.commands_per_stream)
        || input.memory == 0
    {
        return E_INVALIDARG;
    }
    // Converted outputs come in one of these sizes; decoding alone has none.
    match (input.process, input.frames_per_output) {
        (DECODE_OPUS, 0) => {}
        (DECODE_CONVERT_OPUS | CONVERT_PCM, 256 | 480 | 512 | 960 | 1024) => {}
        (DECODE_OPUS | DECODE_CONVERT_OPUS | CONVERT_PCM, _) => return E_INVALIDARG,
        (process, _) => {
            tracing::warn!(process, "audio decoder: unknown processing kind");
            return E_NOTIMPL;
        }
    }
    let Ok(layout) = Layout::from_size_align(input.memory as usize, 16) else {
        return E_INVALIDARG;
    };
    // SAFETY: non-zero size.
    let memory = unsafe { std::alloc::alloc_zeroed(layout) };
    if memory.is_null() {
        return E_OUTOFMEMORY;
    }
    let event = if input.options & RESULT_EVENT != 0 {
        // SAFETY: plain auto-reset event, no name.
        let event = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
        if event.is_null() {
            // SAFETY: allocated above with `layout`.
            unsafe { std::alloc::dealloc(memory, layout) };
            return E_OUTOFMEMORY;
        }
        event
    } else {
        ptr::null_mut()
    };
    let streams = input.streams as usize;
    tracing::info!(
        streams,
        memory = input.memory,
        options = input.options,
        "audio decoder connected"
    );
    let connection = Box::new(Connection {
        memory,
        layout,
        event,
        options: input.options,
        per_stream: input.commands_per_stream,
        process: input.process,
        chunk: input.frames_per_output as usize,
        state: Mutex::new(State {
            streams: (0..streams).map(|_| None).collect(),
            queued: vec![0; streams],
            in_flight: vec![0; streams],
            total_in_flight: 0,
            results: VecDeque::new(),
            commands: 0,
            dequeued: 0,
        }),
        done_cv: Condvar::new(),
    });
    // SAFETY: checked non-null.
    unsafe {
        output.write(ConnectOutput {
            memory: memory.cast(),
            result_event: event,
        });
        raw_handle.write(Box::into_raw(connection));
    }
    S_OK
}

pub extern "system" fn XApuDisconnect(raw_handle: *mut Connection) -> HRESULT {
    if raw_handle.is_null() {
        return E_INVALIDARG;
    }
    // Wait for every in-flight async decode job referencing this connection to finish.
    // SAFETY: made by `XApuConnect`; disconnected once.
    {
        let connection = unsafe { &*raw_handle };
        let mut current_state = lock(connection);
        while current_state.total_in_flight > 0 {
            current_state = connection
                .done_cv
                .wait(current_state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
    // SAFETY: made by `XApuConnect`; disconnected once, and all workers drained above.
    let connection = unsafe { Box::from_raw(raw_handle) };
    if !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { CloseHandle(connection.event) };
    }
    // SAFETY: allocated in `XApuConnect` with this layout.
    unsafe { std::alloc::dealloc(connection.memory, connection.layout) };
    S_OK
}

pub extern "system" fn XApuEnqueueCommand(
    raw_handle: *mut Connection,
    command: *const CommandId,
    total: *mut u32,
) -> HRESULT {
    if raw_handle.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`; every command starts with an id.
    let (connection, identifier) = unsafe { (&*raw_handle, command.read_unaligned()) };
    let mut current_state = lock(connection);
    let stream = identifier.stream as usize;
    if stream >= current_state.streams.len() {
        return INVALID_STREAM;
    }
    if current_state.queued[stream] >= connection.per_stream {
        return QUEUE_FULL;
    }
    if identifier.kind == PROCESS
        && async_opus_enabled()
        && let Some(stream_arc) = current_state.streams[stream].as_ref().map(Arc::clone)
    {
        // SAFETY: a process command is this struct.
        let process_command = unsafe { command.cast::<Process>().read_unaligned() };
        let task = OpusJob {
            conn: raw_handle as usize,
            stream_idx: stream,
            stream: stream_arc,
            id: identifier,
            command: process_command,
            options: connection.options,
            process: connection.process,
            chunk: connection.chunk,
        };
        // Keep submissions ordered under the same lock as their admission counters.
        if opus_pool().send(stream, task).is_ok() {
            current_state.queued[stream] += 1;
            current_state.in_flight[stream] += 1;
            current_state.total_in_flight += 1;
            current_state.commands = current_state.commands.wrapping_add(1);
            if !total.is_null() {
                // SAFETY: optional out parameter.
                unsafe { total.write(current_state.commands) };
            }
            return S_OK;
        }
    }
    // Preserve strict per-stream FIFO order before synchronous control/process commands.
    if current_state.in_flight[stream] > 0 {
        let begin = std::time::Instant::now();
        while current_state.in_flight[stream] > 0 {
            current_state = connection
                .done_cv
                .wait(current_state)
                .unwrap_or_else(|this_error| this_error.into_inner());
        }
        OPUS_BLOCKED.record(begin.elapsed().as_micros() as u64);
    }
    let mut result = ApuResult {
        id: identifier,
        state: 0,
        state_data: 0,
        usec: 0,
        error: S_OK,
        frames: 0,
        output_length: 0,
        output: ptr::null_mut(),
        pitch: 1.0,
        input_length: 0,
        input: ptr::null(),
    };
    let state_ref = &mut *current_state;
    let slot = &mut state_ref.streams[stream];
    match identifier.kind {
        ACTIVATE => {
            // SAFETY: an activate command is this struct.
            let activate = unsafe { command.cast::<Activate>().read_unaligned() };
            let (channels, start_pitch) = (activate.channels, activate.start_pitch);
            tracing::debug!(
                stream,
                channels,
                process = connection.process,
                "audio stream activated"
            );
            result.error = if slot.is_some() {
                ALREADY_ACTIVE
            } else {
                match Stream::new(connection.process, channels, start_pitch) {
                    Some(this_stream) => {
                        *slot = Some(Arc::new(Mutex::new(this_stream)));
                        S_OK
                    }
                    None => {
                        tracing::warn!(
                            stream,
                            channels,
                            process = connection.process,
                            "audio decoder: a stream of these channels is not taken"
                        );
                        E_INVALIDARG
                    }
                }
            };
        }
        DEACTIVATE => {
            *slot = None;
            #[cfg(feature = "diagnostics")]
            opus_log(raw_handle, stream, None);
        }
        RESET => {
            if let Some(this_slot) = slot {
                this_slot
                    .lock()
                    .unwrap_or_else(|this_error| this_error.into_inner())
                    .reset(identifier.options & RESET_DECODER != 0);
            }
        }
        NOTIFY => {}
        PROCESS => {
            // SAFETY: a process command is this struct.
            let command = unsafe { command.cast::<Process>().read_unaligned() };
            match slot {
                Some(this_slot) => {
                    let mut this_this_slot = this_slot
                        .lock()
                        .unwrap_or_else(|this_error| this_error.into_inner());
                    match &mut *this_this_slot {
                        Stream {
                            decoder: Some(this_decoder),
                            converter: None,
                            pcm,
                        } => {
                            process(this_decoder, pcm, connection.options, &command, &mut result);
                        }
                        s => s.convert(connection.options, connection.chunk, &command, &mut result),
                    }
                }
                None => result.error = INVALID_STREAM,
            }
            #[cfg(feature = "diagnostics")]
            opus_log(raw_handle, stream, Some(result.frames));
        }
        _ => return INVALID_COMMAND,
    }
    report(&identifier, connection.process, &result);
    current_state.queued[stream] += 1;
    current_state.commands = current_state.commands.wrapping_add(1);
    current_state.results.push_back(result);
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(current_state.commands) };
    }
    if identifier.options & SIGNAL != 0 && !connection.event.is_null() {
        // SAFETY: our event.
        unsafe { SetEvent(connection.event) };
    }
    S_OK
}

/// The first commands of each outcome are logged (CodeFloe #243: music silent while voices and
/// effects play, with nothing in the log): the first packet decoded, and the first 16 refused
/// with what they were.
fn report(command_id: &CommandId, process: u32, result: &ApuResult) {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    static DECODED: AtomicBool = AtomicBool::new(false);
    static REFUSED: AtomicU32 = AtomicU32::new(0);
    let (kind, stream, error) = (command_id.kind, command_id.stream, result.error);
    let (frames, bytes, input) = (result.frames, result.input_length, result.input);
    if error == S_OK {
        if kind == PROCESS && frames > 0 && !DECODED.swap(true, Ordering::Relaxed) {
            tracing::info!(
                process,
                frames,
                bytes,
                "audio decoder: first packet decoded"
            );
        }
        return;
    }
    if REFUSED.fetch_add(1, Ordering::Relaxed) >= 16 {
        return;
    }
    let head: Vec<u8> = if input.is_null() || bytes == 0 {
        Vec::new()
    } else {
        // SAFETY: the title's input in its connection memory, as decoded above.
        unsafe { slice::from_raw_parts(input, (bytes as usize).min(8)) }.to_vec()
    };
    tracing::warn!(
        kind,
        stream,
        process,
        error = format_args!("{error:#x}"),
        bytes,
        head = format_args!("{head:02x?}"),
        "audio decoder: command refused (the first 16 are logged)"
    );
}

/// An active stream: its Opus decoder (decoding kinds), its converter
/// (converting kinds), and a reusable PCM scratch buffer (avoids a 46 KiB
/// heap allocation + zeroing on every packet).
struct Stream {
    decoder: Option<OpusDecoder>,
    converter: Option<Converter>,
    pcm: Vec<f32>,
}

impl Stream {
    fn new(process: u32, channels: u32, start_pitch: f32) -> Option<Stream> {
        if !(1..=2).contains(&channels) {
            return None;
        }
        let channels = channels as usize;
        let decoder = match process {
            CONVERT_PCM => None,
            _ => Some(OpusDecoder::new(48_000, channels).ok()?),
        };
        let pcm = if decoder.is_some() {
            vec![0f32; MAX_FRAMES * channels]
        } else {
            Vec::new()
        };
        let converter = (process != DECODE_OPUS).then(|| Converter::new(channels, start_pitch));
        Some(Stream {
            decoder,
            converter,
            pcm,
        })
    }

    /// Back to as activated: the decoder and the converter, or with
    /// `XApuCommandOptions::Decoder` the decoder only.
    fn reset(&mut self, decoder_only: bool) {
        if let Some(this_decoder) = &mut self.decoder {
            let _ = this_decoder.reset_state();
        }
        if let Some(this_converter) = &mut self.converter
            && !decoder_only
        {
            this_converter.reset();
        }
    }

    /// One command of a converting kind: its frames (an Opus packet decoded,
    /// from `first_frame` on and at most `frame_count`, or the title's float
    /// PCM) go into the converter, and a whole output of converted frames
    /// comes out once there is one (all there is, with `Flush`).
    fn convert(&mut self, options: u32, chunk: usize, command: &Process, result: &mut ApuResult) {
        let Some(converter) = &mut self.converter else {
            result.error = INVALID_STREAM;
            return;
        };
        let channels = converter.channels;
        let (input, input_length) = (command.input, command.input_length);
        let (output, output_length) = (command.output, command.output_length);
        (result.input, result.input_length, result.output) = (input, input_length, output);
        if output.is_null() || (input_length > 0 && input.is_null()) {
            result.error = E_INVALIDARG;
            return;
        }
        if input_length > 0 {
            // SAFETY: the title's input in its connection memory.
            let raw_bytes = unsafe { slice::from_raw_parts(input, input_length as usize) };
            match &mut self.decoder {
                Some(decoder) => {
                    let Some(retained) = decode_into_scratch(
                        decoder,
                        raw_bytes,
                        &mut self.pcm,
                        command.first_frame,
                        command.frame_count as usize,
                    ) else {
                        result.error = BAD_PACKET;
                        return;
                    };
                    converter.input.extend_from_slice(retained);
                }
                None => {
                    let chunks = raw_bytes.as_chunks::<4>().0;
                    let total = chunks.len() / channels;
                    converter.input.reserve(total * channels);
                    if options & DEINTERLEAVED_INPUT != 0 && channels == 2 {
                        for index in 0..total {
                            converter.input.push(f32::from_le_bytes(chunks[index]));
                            converter
                                .input
                                .push(f32::from_le_bytes(chunks[total + index]));
                        }
                    } else {
                        converter.input.extend(
                            chunks[..total * channels]
                                .iter()
                                .map(|this_chunk| f32::from_le_bytes(*this_chunk)),
                        );
                    }
                }
            }
        }
        let total_input_frames = converter.input_frames();
        let consumed = converter.run(command.target_pitch, command.pitch_ramp);
        let used_here = consumed.min(total_input_frames);

        let deinterleaved = options & DEINTERLEAVED_OUTPUT != 0 && channels == 2;
        let prepared = converter.output.len() / channels;
        let flush = command.id.options & FLUSH != 0;
        let mut give = if prepared >= chunk {
            chunk
        } else if flush {
            prepared
        } else {
            0
        };
        // Room: a deinterleaved output has its second channel at `chunk`.
        let space_left = output_length as usize / 4;
        give = give.min(if deinterleaved {
            space_left.saturating_sub(chunk).min(chunk)
        } else {
            space_left / channels
        });
        // SAFETY: inside the title's output buffer of `output_length` bytes
        // (checked against `room` above), written as bytes: it need not be
        // aligned.
        let write = |location: usize, amount: f32| unsafe {
            output
                .add(location * 4)
                .cast::<[u8; 4]>()
                .write_unaligned(amount.to_le_bytes())
        };
        let samples = give * channels;
        let values = converter.output.range(..samples).enumerate();
        if deinterleaved {
            values.for_each(|(i, &v)| write(i / 2 + (i % 2) * chunk, v));
        } else {
            values.for_each(|(i, &v)| write(i, v));
        }
        converter.output.drain(..samples);
        let left = converter.output.len() / channels;
        result.frames = give as u32;
        result.output_length = match (give, deinterleaved) {
            (0, _) => 0,
            (_, true) => ((chunk + give) * 4) as u32,
            _ => (give * channels * 4) as u32,
        };
        result.pitch = converter.pitch;
        result.state = (u32::from(give > 0) * OUTPUT_READY)
            | if left >= chunk {
                MORE_OUTPUT_AVAILABLE
            } else {
                NEED_MORE_INPUT
            };
        // As u16s: converted frames kept, input frames converted by this
        // command, an internal value, input frames kept unconverted.
        let retained = converter.input_frames() as u64;
        result.state_data = (left as u64).min(0xffff)
            | (used_here as u64).min(0xffff) << 16
            | retained.min(0xffff) << 48;
    }
}

/// `XApuStateOptions`.
const OUTPUT_READY: u32 = 1;
const NEED_MORE_INPUT: u32 = 2;
const MORE_OUTPUT_AVAILABLE: u32 = 4;

/// The pitches the converter takes (1/8 to 8/1).
const PITCHES: RangeInclusive<f32> = 0.125..=8.0;

/// A stream's sample-rate converter: `pitch` input frames per output frame,
/// read between neighbouring input frames (linear), the pitch moving toward
/// each command's target by its ramp rate per output frame.
struct Converter {
    channels: usize,
    start_pitch: f32,
    pitch: f32,
    /// Input frames not used up yet (interleaved, starting at `input_head`),
    /// and where in them the next output frame is read.
    input: Vec<f32>,
    input_head: usize,
    pos: f64,
    /// Converted frames not given out yet (interleaved).
    output: VecDeque<f32>,
}

impl Converter {
    fn new(channels: usize, start_pitch: f32) -> Converter {
        let start_pitch = if start_pitch.is_finite() {
            start_pitch.clamp(*PITCHES.start(), *PITCHES.end())
        } else {
            1.0
        };
        Converter {
            channels,
            start_pitch,
            pitch: start_pitch,
            input: Vec::new(),
            input_head: 0,
            pos: 0.0,
            output: VecDeque::new(),
        }
    }

    fn reset(&mut self) {
        self.pitch = self.start_pitch;
        self.input.clear();
        self.input_head = 0;
        self.pos = 0.0;
        self.output.clear();
    }

    fn input_frames(&self) -> usize {
        (self.input.len() - self.input_head) / self.channels
    }

    /// Converts as far as the input reaches (an output frame needs the
    /// input frame after its position); the input frames used up.
    // shortcut: linear interpolation, not the hardware's filter.
    fn run(&mut self, target: f32, ramp: f32) -> usize {
        let channels = self.channels;
        let active = &self.input[self.input_head..];
        let frames = active.len() / channels;
        let target = if target.is_finite() {
            target.clamp(*PITCHES.start(), *PITCHES.end())
        } else {
            self.pitch
        };
        let ramp = ramp.abs();
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for index in 0..channels {
                let (left, right) = (
                    active[i * channels + index],
                    active[(i + 1) * channels + index],
                );
                self.output.push_back(left + (right - left) * t);
            }
            self.pos += f64::from(self.pitch);
            // No ramp: straight to the target.
            self.pitch = if ramp == 0.0 {
                target
            } else if self.pitch < target {
                (self.pitch + ramp).min(target)
            } else {
                (self.pitch - ramp).max(target)
            };
        }
        let consumed = (self.pos as usize).min(frames);
        self.input_head += consumed * channels;
        self.pos -= consumed as f64;
        self.compact_input();
        consumed
    }

    /// Reclaims consumed prefix without shifting on every command: clears
    /// immediately when empty, or compacts once at least half of `input` has
    /// been consumed.
    fn compact_input(&mut self) {
        if self.input_head == 0 {
            return;
        }
        let remaining = self.input.len() - self.input_head;
        if remaining == 0 {
            self.input.clear();
            self.input_head = 0;
        } else if self.input_head * 2 >= self.input.len() {
            self.input.copy_within(self.input_head.., 0);
            self.input.truncate(remaining);
            self.input_head = 0;
        }
    }
}

/// `VELO_VOICE_LOG=<ms>`: every `ms`, a line per active stream with the
/// frames decoded for it since it was activated (`None`: deactivated).
#[cfg(feature = "diagnostics")]
fn opus_log(connection: *const Connection, stream: usize, frames: Option<u32>) {
    use std::collections::BTreeMap;
    use std::time::Instant;
    type Log = (Option<Instant>, BTreeMap<(usize, usize), u64>);
    static LOG: Mutex<Log> = Mutex::new((None, BTreeMap::new()));
    let Some(millis) = super::audio::voice_log_ms() else {
        return;
    };
    let mut log = LOG.lock().unwrap_or_else(|error| error.into_inner());
    let lookup_key = (connection as usize, stream);
    let Some(frames) = frames else {
        log.1.remove(&lookup_key);
        return;
    };
    *log.1.entry(lookup_key).or_default() += u64::from(frames);
    if log
        .0
        .is_some_and(|value| value.elapsed().as_millis() < millis)
    {
        return;
    }
    log.0 = Some(Instant::now());
    for (&(connection, stream), &frames) in &log.1 {
        tracing::info!(
            connection = format_args!("{connection:#x}"),
            stream,
            frames,
            "Opus stream position"
        );
    }
}

/// Decodes one Opus packet into `pcm`, returning the requested frame slice
/// (`first_frame..`, at most `max_frames` frames), or `None` on a bad packet.
fn decode_into_scratch<'a>(
    decoder: &mut OpusDecoder,
    packet: &[u8],
    pcm: &'a mut Vec<f32>,
    first_frame: u32,
    maximum_frames: usize,
) -> Option<&'a [f32]> {
    let channels = decoder.channels();
    let needed = MAX_FRAMES * channels;
    if pcm.len() < needed {
        pcm.resize(needed, 0.0);
    }
    let decoded = decoder
        .decode(packet, MAX_FRAMES, &mut pcm[..needed])
        .ok()?;
    let first = (first_frame as usize).min(decoded);
    let total = (decoded - first).min(maximum_frames);
    Some(&pcm[first * channels..(first + total) * channels])
}

/// Decodes one packet into the command's output buffer, keeping the frames
/// from `first_frame` on, at most `frame_count` of them.
fn process(
    decoder: &mut OpusDecoder,
    pcm: &mut Vec<f32>,
    options: u32,
    command: &Process,
    result: &mut ApuResult,
) {
    let channels = decoder.channels();
    let (input, input_length) = (command.input, command.input_length);
    let (output, output_length) = (command.output, command.output_length);
    result.input = input;
    result.input_length = input_length;
    result.output = output;
    if input.is_null() || output.is_null() || input_length == 0 {
        result.error = E_INVALIDARG;
        return;
    }
    // SAFETY: the title's packet in its connection memory.
    let packet = unsafe { slice::from_raw_parts(input, input_length as usize) };
    let maximum_frames =
        (command.frame_count as usize).min(output_length as usize / (4 * channels));
    let Some(retained) =
        decode_into_scratch(decoder, packet, pcm, command.first_frame, maximum_frames)
    else {
        result.error = BAD_PACKET;
        return;
    };
    let frames = retained.len() / channels;
    let raw_bytes = retained.len() * 4;
    if raw_bytes > 0 {
        // SAFETY: `output` is non-null and holds at least `bytes <= output_length` bytes;
        // writing raw bytes avoids requiring 4-byte alignment on the title's `*mut u8`.
        let out = unsafe { slice::from_raw_parts_mut(output, raw_bytes) };
        if options & DEINTERLEAVED_OUTPUT != 0 && channels == 2 {
            let (left, right) = out.split_at_mut(frames * 4);
            let (left, _) = left.as_chunks_mut::<4>();
            let (right, _) = right.as_chunks_mut::<4>();
            for (index, frame) in retained.as_chunks::<2>().0.iter().enumerate() {
                left[index] = frame[0].to_le_bytes();
                right[index] = frame[1].to_le_bytes();
            }
        } else {
            for (target, &sample) in out.as_chunks_mut::<4>().0.iter_mut().zip(retained) {
                *target = sample.to_le_bytes();
            }
        }
    }
    result.frames = frames as u32;
    result.output_length = raw_bytes as u32;
}

pub extern "system" fn XApuDequeueResult(
    raw_handle: *mut Connection,
    apu_result: *mut ApuResult,
) -> HRESULT {
    if raw_handle.is_null() || apu_result.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: a connection from `XApuConnect`.
    let mut current_state = lock(unsafe { &*raw_handle });
    let Some(result) = current_state.results.pop_front() else {
        if current_state.total_in_flight != 0 {
            OPUS_PENDING.hit();
        }
        return PENDING_RESULTS;
    };
    let stream = result.id.stream as usize;
    current_state.queued[stream] -= 1;
    current_state.dequeued = current_state.dequeued.wrapping_add(1);
    // SAFETY: the title passes room for one result.
    unsafe { apu_result.write_unaligned(result) };
    S_OK
}

pub extern "system" fn XApuGetResultCount(raw_handle: *mut Connection, total: *mut u32) -> u32 {
    if raw_handle.is_null() {
        return 0;
    }
    // SAFETY: a connection from `XApuConnect`.
    let current_state = lock(unsafe { &*raw_handle });
    if !total.is_null() {
        // SAFETY: optional out parameter.
        unsafe { total.write(current_state.dequeued) };
    }
    current_state.results.len() as u32
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "apu",
        dlls: &["xapu.dll"],
        exports: vec![
            hle_export!(XApuConnect),
            hle_export!(XApuDisconnect),
            hle_export!(XApuEnqueueCommand),
            hle_export!(XApuDequeueResult),
            hle_export!(XApuGetResultCount),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::{Application, OpusEncoder};
    use std::mem::MaybeUninit;
    use std::ptr;
    use std::thread;
    use std::time::Duration;

    fn id(category: u32, stream: u32) -> CommandId {
        CommandId {
            kind: category,
            stream,
            sequence: 7,
            options: 0,
            context: 0x1234,
        }
    }

    #[test]
    fn the_converter_follows_its_pitch() {
        // Pitch 1: the input as it is (behind by the one frame it needs).
        let mut converter = Converter::new(1, 1.0);
        converter.input.extend((0..100).map(|index| index as f32));
        assert_eq!(converter.run(1.0, 0.0), 99);
        assert_eq!(
            converter.output.iter().copied().collect::<Vec<_>>(),
            (0..99).map(|index| index as f32).collect::<Vec<_>>()
        );
        // Pitch 2: every other frame; half as many.
        let mut converter = Converter::new(2, 2.0);
        converter
            .input
            .extend((0..200).flat_map(|index| [index as f32, -(index as f32)]));
        converter.run(2.0, 0.0);
        assert_eq!(converter.output.len() / 2, 100);
        assert_eq!((converter.output[2], converter.output[3]), (2.0, -2.0));
        // Pitch 0.5: between frames, twice as many.
        let mut converter = Converter::new(1, 0.5);
        converter.input.extend([0.0, 1.0, 2.0]);
        converter.run(0.5, 0.0);
        assert_eq!(
            converter.output.iter().copied().collect::<Vec<_>>(),
            [0.0, 0.5, 1.0, 1.5]
        );
        // A ramp moves the pitch by its rate per output frame, up to the target.
        let mut converter = Converter::new(1, 1.0);
        converter.input.extend(std::iter::repeat_n(0.0, 50));
        converter.run(1.5, 0.01);
        assert!(
            (converter.pitch - 1.4).abs() < 0.02 || converter.pitch == 1.5,
            "{}",
            converter.pitch
        );
        converter.input.extend(std::iter::repeat_n(0.0, 500));
        converter.run(1.5, 0.01);
        assert_eq!(converter.pitch, 1.5);
        // Pitches outside 1/8 to 8 are taken to the nearest.
        assert_eq!(Converter::new(1, 20.0).pitch, 8.0);
    }

    fn connect(process: u32, chunk: u32, options: u32) -> (*mut Connection, *mut u8) {
        let input = ConnectInput {
            process,
            streams: 2,
            commands_per_stream: 4,
            memory: 0x4_0000,
            frames_per_output: chunk,
            options,
        };
        let mut output = ConnectOutput {
            memory: ptr::null_mut(),
            result_event: ptr::null_mut(),
        };
        let mut raw_handle = ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut raw_handle), S_OK);
        (raw_handle, output.memory.cast())
    }

    fn run(raw_handle: *mut Connection, command: *const CommandId) -> ApuResult {
        assert_eq!(
            XApuEnqueueCommand(raw_handle, command, ptr::null_mut()),
            S_OK
        );
        let mut result = MaybeUninit::<ApuResult>::zeroed();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let status_code = XApuDequeueResult(raw_handle, result.as_mut_ptr());
            if status_code == S_OK {
                break;
            }
            assert_eq!(status_code, PENDING_RESULTS);
            assert!(
                std::time::Instant::now() < deadline,
                "async Opus result timed out"
            );
            thread::yield_now();
        }
        // SAFETY: written above.
        unsafe { result.assume_init() }
    }

    fn activate(stream: u32, channels: u32, pitch: f32) -> Activate {
        Activate {
            id: id(ACTIVATE, stream),
            channels,
            init_length: 0,
            init: ptr::null(),
            start_pitch: pitch,
            processing_length: 0,
            processing: ptr::null_mut(),
        }
    }

    /// Float PCM converted at pitch 1 comes out in whole outputs of the
    /// connection's size, the rest kept; `Flush` gives out what there is.
    #[test]
    fn pcm_converts_in_whole_outputs() {
        // A converting kind needs an output size; decoding alone has none.
        let bad = ConnectInput {
            process: CONVERT_PCM,
            streams: 1,
            commands_per_stream: 1,
            memory: 0x1000,
            frames_per_output: 300,
            options: 0,
        };
        let mut connect_output = ConnectOutput {
            memory: ptr::null_mut(),
            result_event: ptr::null_mut(),
        };
        let mut null_mut_result = ptr::null_mut();
        assert_eq!(
            XApuConnect(&bad, &mut connect_output, &mut null_mut_result),
            E_INVALIDARG
        );

        for deinterleaved in [false, true] {
            let options = if deinterleaved {
                DEINTERLEAVED_OUTPUT
            } else {
                0
            };
            let (raw_handle, base) = connect(CONVERT_PCM, 256, options);
            let begin = activate(0, 2, 1.0);
            let error = run(raw_handle, (&raw const begin).cast()).error;
            assert_eq!(error, S_OK);
            // 200 stereo frames: left counts up, right down.
            let frames = 200usize;
            let samples: Vec<f32> = (0..frames)
                .flat_map(|index| [index as f32, -(index as f32)])
                .collect();
            // SAFETY: inside the connection memory.
            unsafe {
                ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), base, samples.len() * 4)
            };
            let mut command = Process {
                id: id(PROCESS, 0),
                pitch_ramp: 0.0,
                target_pitch: 1.0,
                first_frame: 0,
                frame_count: frames as u32,
                input_length: (samples.len() * 4) as u32,
                input: base,
                output_length: 256 * 2 * 4,
                output: base.wrapping_add(0x1_0000),
            };
            // 199 converted: less than an output, kept.
            let first = run(raw_handle, (&raw const command).cast());
            let (error, given, current_state, payload) =
                (first.error, first.frames, first.state, first.state_data);
            assert_eq!(
                (error, given, current_state & NEED_MORE_INPUT),
                (S_OK, 0, NEED_MORE_INPUT)
            );
            assert_eq!(payload & 0xffff, 199, "converted and kept");
            // 399 converted: one output of 256 frames, 143 kept.
            let second = run(raw_handle, (&raw const command).cast());
            let (given, current_state, payload) = (second.frames, second.state, second.state_data);
            assert_eq!((given, current_state & OUTPUT_READY), (256, OUTPUT_READY));
            assert_eq!(payload & 0xffff, 143);
            let frame = |number: usize| {
                // SAFETY: the preceding command initialized the output. Borrow
                // only between commands so the next writer owns the buffer.
                let pcm = unsafe {
                    std::slice::from_raw_parts(base.wrapping_add(0x1_0000).cast::<f32>(), 512)
                };
                if deinterleaved {
                    (pcm[number], pcm[256 + number])
                } else {
                    (pcm[2 * number], pcm[2 * number + 1])
                }
            };
            for item in [0, 1, 199, 200, 255] {
                assert_eq!(
                    frame(item),
                    ((item % 200) as f32, -((item % 200) as f32)),
                    "frame {item}"
                );
            }
            // Flush: the 143 kept (and what this command adds) at once.
            command.id.options = FLUSH;
            command.input_length = 0;
            let flushed = run(raw_handle, (&raw const command).cast());
            let (given, raw_bytes) = (flushed.frames, flushed.output_length);
            assert_eq!(
                (given, raw_bytes),
                (143, 4 * if deinterleaved { 256 + 143 } else { 2 * 143 })
            );
            assert_eq!(frame(0), (56.0, -56.0));
            assert_eq!(frame(142), (198.0, -198.0));
            assert_eq!(XApuDisconnect(raw_handle), S_OK);
        }
    }

    /// Opus decoded and converted at pitch 2: half the frames, in outputs.
    #[test]
    fn decoded_opus_converts_at_its_pitch() {
        let tone: Vec<f32> = (0..960)
            .map(|index| (index as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let encode_result = encoder.encode(&tone, 960, &mut packet).unwrap();
        let (raw_handle, base) = connect(DECODE_CONVERT_OPUS, 480, 0);
        let begin = activate(1, 1, 2.0);
        let error = run(raw_handle, (&raw const begin).cast()).error;
        assert_eq!(error, S_OK);
        // SAFETY: inside the connection memory.
        unsafe { ptr::copy_nonoverlapping(packet.as_ptr(), base, encode_result) };
        let command = Process {
            id: id(PROCESS, 1),
            pitch_ramp: 0.0,
            target_pitch: 2.0,
            first_frame: 0,
            frame_count: u32::MAX,
            input_length: encode_result as u32,
            input: base,
            output_length: 480 * 4,
            output: base.wrapping_add(0x1_0000),
        };
        // 960 frames at pitch 2: 480 out, one whole output.
        let result = run(raw_handle, (&raw const command).cast());
        let (error, frames, pitch) = (result.error, result.frames, result.pitch);
        assert_eq!((error, frames, pitch), (S_OK, 480, 2.0));
        assert_eq!(XApuDisconnect(raw_handle), S_OK);
    }

    #[test]
    fn decodes_opus_as_the_title_drives_it() {
        assert_eq!(size_of::<ApuResult>(), 0x50);
        // 256 mono/stereo streams, two commands each, as the title connects.
        let input = ConnectInput {
            process: DECODE_OPUS,
            streams: 256,
            commands_per_stream: 2,
            memory: 0x10_4000,
            frames_per_output: 0,
            options: 1,
        };
        let mut output = ConnectOutput {
            memory: ptr::null_mut(),
            result_event: ptr::null_mut(),
        };
        let mut raw_handle = ptr::null_mut();
        assert_eq!(XApuConnect(&input, &mut output, &mut raw_handle), S_OK);
        let base = output.memory.cast::<u8>();

        let activate = Activate {
            id: id(ACTIVATE, 3),
            channels: 2,
            init_length: 0,
            init: ptr::null(),
            start_pitch: 1.0,
            processing_length: 0,
            processing: ptr::null_mut(),
        };
        assert_eq!(
            XApuEnqueueCommand(raw_handle, (&raw const activate).cast(), ptr::null_mut()),
            S_OK
        );

        // A 20 ms stereo packet of a 440 Hz tone.
        let tone: Vec<f32> = (0..960 * 2)
            .map(|index| {
                ((index / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let encode_result = encoder.encode(&tone, 960, &mut packet).unwrap();
        // SAFETY: inside the connection memory.
        unsafe { ptr::copy_nonoverlapping(packet.as_ptr(), base, encode_result) };
        let process = Process {
            id: id(PROCESS, 3),
            pitch_ramp: 0.0,
            target_pitch: 1.0,
            first_frame: 0,
            frame_count: 960,
            input_length: encode_result as u32,
            input: base,
            output_length: 0xf00 * 2,
            output: base.wrapping_add(0x14000),
        };
        let mut total = 0;
        assert_eq!(
            XApuEnqueueCommand(raw_handle, (&raw const process).cast(), &mut total),
            S_OK
        );
        assert_eq!(total, 2);
        // Two results queued for stream 3: its queue is full.
        assert_eq!(
            XApuEnqueueCommand(raw_handle, (&raw const process).cast(), &mut total),
            QUEUE_FULL
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while XApuGetResultCount(raw_handle, ptr::null_mut()) < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for async APU results"
            );
            thread::yield_now();
        }
        assert_eq!(XApuGetResultCount(raw_handle, ptr::null_mut()), 2);

        let mut result = MaybeUninit::<ApuResult>::zeroed();
        assert_eq!(XApuDequeueResult(raw_handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let first = unsafe { result.assume_init() };
        let (category, error, context) = (first.id.kind, first.error, first.id.context);
        assert_eq!((category, error, context), (ACTIVATE, S_OK, 0x1234));
        assert_eq!(XApuDequeueResult(raw_handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let decoded = unsafe { result.assume_init() };
        let (category, error, frames, length) = (
            decoded.id.kind,
            decoded.error,
            decoded.frames,
            decoded.output_length,
        );
        assert_eq!(
            (category, error, frames, length),
            (PROCESS, S_OK, 960, 960 * 8)
        );
        // SAFETY: the decoder wrote 960 stereo frames there.
        let pcm =
            unsafe { std::slice::from_raw_parts(base.wrapping_add(0x14000).cast::<f32>(), 1920) };
        let energy: f32 = pcm.iter().map(|this_pcm| this_pcm * this_pcm).sum::<f32>() / 1920.0;
        assert!(energy > 0.01, "decoded a tone, energy {energy}");
        assert_eq!(
            XApuDequeueResult(raw_handle, result.as_mut_ptr()),
            PENDING_RESULTS
        );
        let mut dequeued = 0;
        assert_eq!(XApuGetResultCount(raw_handle, &mut dequeued), 0);
        assert_eq!(dequeued, 2);

        // A process on a stream that was never activated fails in its result.
        let mut stray = process;
        stray.id.stream = 4;
        assert_eq!(
            XApuEnqueueCommand(raw_handle, (&raw const stray).cast(), &mut total),
            S_OK
        );
        assert_eq!(XApuDequeueResult(raw_handle, result.as_mut_ptr()), S_OK);
        // SAFETY: written above.
        let error = unsafe { result.assume_init() }.error;
        assert_eq!(error, INVALID_STREAM);
        assert_eq!(XApuDisconnect(raw_handle), S_OK);
    }

    #[test]
    fn decodes_into_unaligned_output_interleaved_and_deinterleaved() {
        let tone: Vec<f32> = (0..960 * 2)
            .map(|index| {
                let phase = (index / 2) as f32 * std::f32::consts::TAU / 48_000.0;
                if index % 2 == 0 {
                    (phase * 440.0).sin() * 0.5
                } else {
                    (phase * 880.0).sin() * 0.25
                }
            })
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 2, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let encode_result = encoder.encode(&tone, 960, &mut packet).unwrap();

        for (options, deinterleaved) in [(0u32, false), (DEINTERLEAVED_OUTPUT, true)] {
            let input = ConnectInput {
                process: DECODE_OPUS,
                streams: 4,
                commands_per_stream: 4,
                memory: 0x4_0000,
                frames_per_output: 0,
                options,
            };
            let mut output = ConnectOutput {
                memory: ptr::null_mut(),
                result_event: ptr::null_mut(),
            };
            let mut raw_handle = ptr::null_mut();
            assert_eq!(XApuConnect(&input, &mut output, &mut raw_handle), S_OK);
            let base = output.memory.cast::<u8>();

            // Invalid channel counts fail cleanly without activating the stream.
            for bad_channels in [0u32, 3, u32::MAX] {
                let bad = Activate {
                    id: id(ACTIVATE, 0),
                    channels: bad_channels,
                    init_length: 0,
                    init: ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(raw_handle, (&raw const bad).cast(), ptr::null_mut()),
                    S_OK
                );
                let mut resource = MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(raw_handle, resource.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { resource.assume_init() }.error;
                assert_eq!(err, E_INVALIDARG, "channels={bad_channels}");
            }

            // Activate two identical stereo decoders so aligned and unaligned outputs match bit-for-bit.
            for stream in [0u32, 1] {
                let activate = Activate {
                    id: id(ACTIVATE, stream),
                    channels: 2,
                    init_length: 0,
                    init: ptr::null(),
                    start_pitch: 1.0,
                    processing_length: 0,
                    processing: ptr::null_mut(),
                };
                assert_eq!(
                    XApuEnqueueCommand(raw_handle, (&raw const activate).cast(), ptr::null_mut()),
                    S_OK
                );
                let mut resource = MaybeUninit::<ApuResult>::zeroed();
                assert_eq!(XApuDequeueResult(raw_handle, resource.as_mut_ptr()), S_OK);
                // SAFETY: written by `XApuDequeueResult`.
                let err = unsafe { resource.assume_init() }.error;
                assert_eq!(err, S_OK);
            }

            // SAFETY: inside the connection memory.
            unsafe { ptr::copy_nonoverlapping(packet.as_ptr(), base, encode_result) };
            let aligned_out = base.wrapping_add(0x10000);
            let unaligned_out = base.wrapping_add(0x20001); // 1 mod 4: misaligned for f32

            for (stream, out_pointer, frame_count) in [
                (0u32, aligned_out, 960u32),
                (1u32, unaligned_out, 960u32),
                (1u32, base.wrapping_add(0x30003), 0u32), // zero frames at misaligned ptr
            ] {
                let proc_command = Process {
                    id: id(PROCESS, stream),
                    pitch_ramp: 0.0,
                    target_pitch: 1.0,
                    first_frame: 0,
                    frame_count,
                    input_length: encode_result as u32,
                    input: base,
                    output_length: 960 * 8,
                    output: out_pointer,
                };
                let decoded = run(raw_handle, (&raw const proc_command).cast());
                let (err, frames, length) = (decoded.error, decoded.frames, decoded.output_length);
                assert_eq!((err, frames, length), (S_OK, frame_count, frame_count * 8));
            }

            // SAFETY: both output regions are inside connection memory and hold 960 * 8 bytes.
            let (aligned_bytes, unaligned_bytes) = unsafe {
                (
                    std::slice::from_raw_parts(aligned_out, 960 * 8),
                    std::slice::from_raw_parts(unaligned_out, 960 * 8),
                )
            };
            assert_eq!(
                unaligned_bytes, aligned_bytes,
                "unaligned output must match aligned output (deinterleaved={deinterleaved})"
            );
            let samples: Vec<f32> = unaligned_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|item| f32::from_le_bytes(*item))
                .collect();
            let energy: f32 =
                samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32;
            assert!(
                energy > 0.01,
                "expected decoded tone (deinterleaved={deinterleaved}), energy={energy}"
            );
            assert_eq!(XApuDisconnect(raw_handle), S_OK);
        }
    }

    #[test]
    fn converter_compacts_input_lazily_and_reuses_capacity() {
        let mut conv = Converter::new(2, 1.0);
        for index in 0..8 {
            conv.input.push(index as f32);
            conv.input.push(-(index as f32));
        }
        let cap_before = conv.input.capacity();
        // Advance halfway: input_head < len / 2 until consumed >= len / 2.
        let consumed = conv.run(1.0, 0.0);
        assert_eq!(consumed, 7);
        assert_eq!(
            conv.input_head, 0,
            ">= half consumed should trigger compaction"
        );
        assert_eq!(conv.input_frames(), 1);
        assert_eq!(&conv.input, &[7.0, -7.0]);
        assert_eq!(conv.input.capacity(), cap_before);

        // Append lots so remaining keeps input_head < half, then check output consistency.
        for index in 8..20 {
            conv.input.push(index as f32);
            conv.input.push(-(index as f32));
        }
        conv.input_head = 0;
        // Consume only 2 of 13 frames by temporarily checking compact_input threshold directly.
        conv.input_head = 4; // 4 < 26 / 2
        conv.compact_input();
        assert_eq!(conv.input_head, 4, "prefix under half stays unshifted");
        assert_eq!(conv.input_frames(), 11);

        conv.reset();
        assert_eq!(conv.input_head, 0);
        assert_eq!(conv.input_frames(), 0);
        assert!(conv.output.is_empty());
    }

    #[test]
    fn decode_into_scratch_reuses_buffer_without_shrinking() {
        let tone: Vec<f32> = (0..960)
            .map(|index| (index as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let mut encoder = OpusEncoder::new(48_000, 1, Application::Audio).unwrap();
        let mut packet = [0u8; 1500];
        let encode_result = encoder.encode(&tone, 960, &mut packet).unwrap();

        let mut decoder = OpusDecoder::new(48_000, 1).unwrap();
        let mut scratch = Vec::new();
        let first_length =
            decode_into_scratch(&mut decoder, &packet[..encode_result], &mut scratch, 0, 960)
                .expect("first decode")
                .len();
        assert_eq!(first_length, 960);
        let limit = scratch.capacity();
        let pointer = scratch.as_ptr();
        assert!(limit >= MAX_FRAMES);

        let second = decode_into_scratch(
            &mut decoder,
            &packet[..encode_result],
            &mut scratch,
            10,
            100,
        )
        .expect("second decode");
        assert_eq!(second.len(), 100);
        assert_eq!(scratch.capacity(), limit);
        assert_eq!(
            scratch.as_ptr(),
            pointer,
            "scratch buffer should be reused in place"
        );
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(ConnectInput, 24, {
            process: 0, streams: 4, commands_per_stream: 8, memory: 12, frames_per_output: 16, options: 20,
        });
        assert_layout!(ConnectOutput, 16, { memory: 0, result_event: 8 });
        assert_layout!(CommandId, 24, { kind: 0, stream: 4, sequence: 8, options: 12, context: 16 });
        assert_layout!(Activate, 56, {
            id: 0, channels: 24, init_length: 28, init: 32, start_pitch: 40, processing_length: 44,
            processing: 48,
        });
        assert_layout!(Process, 64, {
            id: 0, pitch_ramp: 24, target_pitch: 28, first_frame: 32, frame_count: 36,
            input_length: 40, input: 44, output_length: 52, output: 56,
        });
        assert_layout!(ApuResult, 80, {
            id: 0, state: 24, state_data: 28, usec: 36, error: 44, frames: 48, output_length: 52,
            output: 56, pitch: 64, input_length: 68, input: 72,
        });
    }
}
