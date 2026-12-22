//! Everything the engine records for the Tracy profiler goes through here.
//!
//! The `tracy` feature (`velo`'s feature of that name turns it on) picks one of two backends with
//! the same items in them:
//!
//! - `client` makes the process a Tracy client. It listens on 127.0.0.1, port 8086 or
//!   `TRACY_PORT`, and gathers nothing until `tracy-profiler` or `tracy-capture -a 127.0.0.1`
//!   connects.
//! - `silent` is the ordinary build. Its span and row types have no values, so a [`Zone`] takes no
//!   room and the compiler drops every branch that would record one. Arguments are still
//!   type-checked, and never evaluated.
//!
//! What there is to record with:
//!
//! | | |
//! |---|---|
//! | [`zone!`] | the time until a value is dropped, with a fixed name and maybe a text |
//! | [`zone_fine!`] | the same where it would run thousands of times a frame; needs `VELO_TRACY_FINE=1` |
//! | [`location!`] with [`Zone::at`] | a name picked at run time from a fixed set, one `location!` each |
//! | [`Zone::named`] | a name made at run time |
//! | [`frame_mark`], [`frame_mark_named!`] | the end of a frame, or of a round of other periodic work |
//! | [`plot!`], [`message!`] | a value over time, a line on the timeline |
//! | [`CardRow`] | zones on the graphics card's clock, one row per queue |
//! | [`thread_name`], [`title_thread_name`] | what the profiler calls this thread |

mod macros;

#[cfg(feature = "tracy")]
#[path = "client.rs"]
mod backend;
#[cfg(not(feature = "tracy"))]
#[path = "silent.rs"]
mod backend;

use std::fmt::Arguments;

#[cfg(feature = "tracy")]
#[doc(hidden)]
pub use tracy_client as __client;

/// True in a build that can be profiled. Put figures gathered only for a plot under
/// `if velo_tracy::ON`.
pub const ON: bool = cfg!(feature = "tracy");

/// The name, file and line of a zone; made by [`location!`].
pub type Location = backend::Location;

/// Whether a profiler is listening right now.
#[inline(always)]
pub fn connected() -> bool {
    backend::connected()
}

/// Whether [`zone_fine!`] records (`VELO_TRACY_FINE=1`, looked up once).
#[inline(always)]
pub fn fine() -> bool {
    backend::fine()
}

/// Holds the program until a profiler connects, for at most `VELO_TRACY_WAIT` seconds, and reports
/// on stderr. Returns at once if that is not set. A short run, or the start of a long one, is
/// recorded only if the profiler was there first.
pub fn wait_for_profiler() {
    backend::wait_for_profiler();
}

/// Marks the end of a frame, at the present.
#[inline(always)]
pub fn frame_mark() {
    if connected() {
        backend::frame_mark();
    }
}

/// Names a thread the engine started. On Windows, Tracy also makes it the thread's description.
#[inline(always)]
pub fn thread_name(name: &str) {
    backend::thread_name(name);
}

/// Names a thread of the title's that a call came in on. Only the first call on a thread counts,
/// and a thread that already has a description keeps it.
#[inline(always)]
pub fn title_thread_name(name: &str) {
    backend::title_thread_name(name);
}

/// Time on this thread, from the making of the value to its drop.
#[must_use = "a zone ends when it is dropped"]
pub struct Zone {
    span: Option<backend::Span>,
}

impl Zone {
    /// Records nothing.
    #[inline(always)]
    pub fn off() -> Self {
        Self { span: None }
    }

    /// A zone at `location`, if a profiler is connected.
    #[inline(always)]
    pub fn at(location: &'static Location) -> Self {
        Self::when(connected(), || backend::Span::at(location))
    }

    /// [`Zone::at`] under the condition of [`zone_fine!`].
    #[inline(always)]
    pub fn fine_at(location: &'static Location) -> Self {
        Self::when(fine() && connected(), || backend::Span::at(location))
    }

    /// A zone with a name that is not known until it runs, if a profiler is connected. The name is
    /// sent along with every such zone, so prefer [`Zone::at`] for a fixed set.
    #[inline(always)]
    pub fn named(name: &str) -> Self {
        Self::when(connected(), || backend::Span::named(name))
    }

    #[inline(always)]
    fn when(desired: bool, open: impl FnOnce() -> Option<backend::Span>) -> Self {
        Self {
            span: if desired { open() } else { None },
        }
    }

    /// Whether this zone is recorded, and so whether a text for it is worth making.
    #[inline(always)]
    pub fn on(&self) -> bool {
        self.span.is_some()
    }

    /// Attaches a text, cut to 255 bytes. Formatted only if the zone is recorded.
    #[inline(always)]
    pub fn text(&self, contents: Arguments<'_>) {
        if let Some(span) = &self.span {
            span.text(contents);
        }
    }

    /// Attaches a number.
    #[inline(always)]
    pub fn value(&self, value: u64) {
        if let Some(span) = &self.span {
            span.value(value);
        }
    }
}

/// Zones timed by another clock than this process's: those of one queue of the graphics card.
///
/// A zone is handed over whole, once its start and end by that clock are known, and nests in the
/// profiler if it lies inside another. The profiler tracks open zones by the thread that hands
/// them over, so hand over all of a flight's zones from one thread, uninterrupted, in the order
/// the card ran them. A time over two seconds before the previous one reads as a wrapped clock.
pub struct CardRow(backend::Row);

impl CardRow {
    /// A row for a clock that reads `now` at this call and ticks every `tick_ns` nanoseconds.
    /// `None` unless Tracy is built in and running.
    pub fn new(name: &str, current_time: i64, tick_ns: f32) -> Option<Self> {
        backend::Row::new(name, current_time, tick_ns).map(Self)
    }

    /// Says what the clock reads now. Without this the two clocks drift apart.
    #[inline(always)]
    pub fn sync(&self, current_time: i64) {
        self.0.sync(current_time);
    }

    /// Opens a zone the card began at `at`.
    #[inline(always)]
    pub fn begin(&self, name: &str, location: i64) {
        self.0.begin(name, location);
    }

    /// Closes the innermost open zone, which the card ended at `at`.
    #[inline(always)]
    pub fn end(&self, location: i64) {
        self.0.end(location);
    }
}

/// What [`location!`] points at in a silent build.
#[cfg(not(feature = "tracy"))]
#[doc(hidden)]
pub static __LOCATION: Location = backend::Location;

/// The far side of [`message!`].
#[doc(hidden)]
pub fn __message(contents: Arguments<'_>) {
    backend::message(contents);
}

#[cfg(all(test, not(feature = "tracy")))]
mod tests {
    use super::*;

    #[test]
    fn a_silent_build_evaluates_no_arguments_and_stores_nothing() {
        fn never() -> u32 {
            panic!("evaluated in a build without the profiler")
        }
        assert_eq!(size_of::<Zone>(), 0);
        let zones = [
            zone!("plain"),
            zone!("text", "{}", never()),
            zone_fine!("fine", "{}", never()),
            Zone::at(location!("picked")),
            Zone::named("made"),
        ];
        assert!(zones.iter().all(|zone| !zone.on()));
        plot!("plot", never());
        message!("{}", never());
        frame_mark_named!("round");
        frame_mark();
        assert!(!connected() && !fine() && !ON);
        assert!(CardRow::new("queue", 0, 1.0).is_none());
    }
}
