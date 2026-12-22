//! The backend that talks to Tracy.

use std::cell::Cell;
use std::env;
use std::fmt::{self, Arguments, Write};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tracy_client::{Client, GpuContext, GpuContextType};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadDescription};

pub type Location = tracy_client::SpanLocation;

#[inline(always)]
pub fn connected() -> bool {
    Client::is_connected()
}

#[inline(always)]
pub fn fine() -> bool {
    static FINE: OnceLock<bool> = OnceLock::new();
    *FINE.get_or_init(|| env::var_os("VELO_TRACY_FINE").is_some_and(|value| value == "1"))
}

pub fn wait_for_profiler() {
    let setting = env::var("VELO_TRACY_WAIT").ok();
    let Some(limit) = setting.and_then(|value| value.parse::<f64>().ok()) else {
        return;
    };
    eprintln!("tracy: waiting up to {limit} s for a profiler on 127.0.0.1 (VELO_TRACY_WAIT)");
    let begin = Instant::now();
    let waited = || begin.elapsed().as_secs_f64();
    while !connected() && waited() < limit {
        thread::sleep(Duration::from_millis(10));
    }
    let outcome = if connected() {
        "profiler connected"
    } else {
        "no profiler"
    };
    eprintln!("tracy: {outcome} after {:.1} s", waited());
}

#[inline(always)]
pub fn frame_mark() {
    tracy_client::frame_mark();
}

pub fn message(contents: Arguments<'_>) {
    if let Some(client) = Client::running() {
        client.message(&contents.to_string(), 0);
    }
}

#[inline(always)]
pub fn thread_name(name: &str) {
    if let Some(client) = Client::running() {
        client.set_thread_name(name);
    }
}

#[inline(always)]
pub fn title_thread_name(name: &str) {
    thread_local! {
        static SEEN: Cell<bool> = const { Cell::new(false) };
    }
    if !SEEN.replace(true) && !has_description() {
        thread_name(name);
    }
}

/// Whether this thread was given a (non-empty) description.
fn has_description() -> bool {
    let mut contents = ptr::null_mut();
    // SAFETY: the pseudo-handle of this thread, and a place for the pointer.
    let status = unsafe { GetThreadDescription(GetCurrentThread(), &mut contents) };
    if status < 0 || contents.is_null() {
        return false;
    }
    // SAFETY: on success this is a terminated string that is the caller's to free.
    unsafe {
        let first = contents.read();
        LocalFree(contents.cast());
        first != 0
    }
}

pub struct Span(tracy_client::Span);

impl Span {
    #[inline(always)]
    pub fn at(location: &'static Location) -> Option<Self> {
        Some(Self(Client::running()?.span(location, 0)))
    }

    #[inline(always)]
    pub fn named(name: &str) -> Option<Self> {
        Some(Self(Client::running()?.span_alloc(
            Some(name),
            "",
            "",
            0,
            0,
        )))
    }

    pub fn text(&self, contents: Arguments<'_>) {
        let mut text_line = Line::new();
        let _ = text_line.write_fmt(contents);
        self.0.emit_text(text_line.as_str());
    }

    #[inline(always)]
    pub fn value(&self, value: u64) {
        self.0.emit_value(value);
    }
}

/// A zone's text, on the stack. What does not fit is dropped, never part of a character.
struct Line {
    bytes: [u8; Self::ROOM],
    used: usize,
}

impl Line {
    const ROOM: usize = 255;

    fn new() -> Self {
        Self {
            bytes: [0; Self::ROOM],
            used: 0,
        }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.used]).unwrap_or_default()
    }
}

impl Write for Line {
    fn write_str(&mut self, contents: &str) -> fmt::Result {
        let free = &mut self.bytes[self.used..];
        let fits = contents.floor_char_boundary(free.len());
        free[..fits].copy_from_slice(&contents.as_bytes()[..fits]);
        self.used += fits;
        Ok(())
    }
}

pub struct Row {
    context: GpuContext,
    stamps: AtomicU16,
}

impl Row {
    pub fn new(name: &str, current_time: i64, tick_ns: f32) -> Option<Self> {
        let context = Client::running()?
            .new_gpu_context(
                Some(name),
                GpuContextType::Direct3D12,
                current_time,
                tick_ns,
            )
            .ok()?;
        Some(Self {
            context,
            stamps: AtomicU16::new(0),
        })
    }

    #[inline(always)]
    pub fn sync(&self, current_time: i64) {
        self.context.sync_gpu_time(current_time);
    }

    pub fn begin(&self, name: &str, location: i64) {
        self.stamp(location, |identifier| {
            self.context.begin_span_alloc(name, "", "", 0, identifier)
        });
    }

    pub fn end(&self, location: i64) {
        self.stamp(location, |identifier| self.context.end_span(identifier));
    }

    /// Announces one end of a zone under a fresh id, then gives that id its time. An id is free
    /// again as soon as its time is given, so letting the counter wrap is fine.
    #[inline(always)]
    fn stamp(&self, location: i64, announce: impl FnOnce(u16)) {
        let add = self.stamps.fetch_add(1, Ordering::Relaxed);
        announce(add);
        self.context.upload_gpu_timestamp(add, location);
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! __location {
    ($name:literal) => {
        $crate::__client::span_location!($name)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __frame_mark_named {
    ($name:literal) => {
        $crate::__client::secondary_frame_mark!($name)
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __plot {
    ($name:literal, $value:expr) => {
        $crate::__client::plot!($name, $value)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_keeps_whole_characters_up_to_its_room() {
        let mut text_line = Line::new();
        write!(text_line, "{}é", "a".repeat(254)).unwrap();
        assert_eq!(text_line.as_str(), "a".repeat(254));
        write!(text_line, "bc").unwrap();
        assert_eq!(text_line.as_str(), format!("{}b", "a".repeat(254)));
    }
}
