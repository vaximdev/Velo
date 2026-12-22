//! The public macros. Each is written once: with the silent backend [`connected`](crate::connected)
//! and [`fine`](crate::fine) are constant, so what they guard is compiled away. The three that need
//! a `static` of Tracy's own go through a `__` macro that each backend defines.

/// The `&'static` [`Location`](crate::Location) of a zone, given its name as a string literal.
#[macro_export]
macro_rules! location {
    ($name:literal) => {
        $crate::__location!($name)
    };
}

/// A [`Zone`](crate::Zone) with a literal name and, optionally, a text as for `format!`. Recorded
/// while a profiler is connected; the text is made only then.
#[macro_export]
macro_rules! zone {
    ($name:literal) => {
        if $crate::connected() {
            $crate::Zone::at($crate::location!($name))
        } else {
            $crate::Zone::off()
        }
    };
    ($name:literal, $($text:tt)+) => {{
        let zone = $crate::zone!($name);
        if zone.on() {
            zone.text(format_args!($($text)+));
        }
        zone
    }};
}

/// [`zone!`] for a path that runs thousands of times a frame, such as a list call or a draw's
/// tables. Recorded only with `VELO_TRACY_FINE=1`.
#[macro_export]
macro_rules! zone_fine {
    ($($zone:tt)+) => {
        if $crate::fine() {
            $crate::zone!($($zone)+)
        } else {
            $crate::Zone::off()
        }
    };
}

/// Marks the end of a round of periodic work other than the frame. Each literal name is a set of
/// its own.
#[macro_export]
macro_rules! frame_mark_named {
    ($name:literal) => {
        if $crate::connected() {
            $crate::__frame_mark_named!($name);
        }
    };
}

/// Adds a number, converted with `as f64`, to the plot with this literal name. Evaluated only while
/// a profiler is connected.
#[macro_export]
macro_rules! plot {
    ($name:literal, $value:expr) => {
        if $crate::connected() {
            $crate::__plot!($name, ($value) as f64);
        }
    };
}

/// Puts a line on the timeline, written as for `format!`. Made only while a profiler is connected.
#[macro_export]
macro_rules! message {
    ($($text:tt)+) => {
        if $crate::connected() {
            $crate::__message(format_args!($($text)+));
        }
    };
}
