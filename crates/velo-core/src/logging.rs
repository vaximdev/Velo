//! The log of every binary: `tracing`, to stderr.
//!
//! | Variable | |
//! |---|---|
//! | `VELO_LOG`, else `RUST_LOG` | the filter, such as `velo_loader=trace,info` |
//! | `VELO_LOG_FILE` | an absolute path outside the source tree that gets the lines too, without colors. Started over each run. For Proton, where stderr can get lost |
//! | `VELO_LOG_SYNC=1` | each line is written by the thread that logs it, and none is dropped |
//!
//! A release build logs `info` and above, whatever the filter says. The `diagnostics` feature
//! lifts that, and makes the debug lines of Velo's own crates part of the default.
//!
//! A line goes through three parts: `init` below sets up what formats it; [`queue`] takes it over
//! from the thread that logged it, because a write to stderr can stall for tens of milliseconds
//! and that thread is often the one presenting frames; [`sink`] writes it.

mod queue;
mod sink;

use crate::switch;
use std::env;
use std::io::{self, IsTerminal, Write};
use std::mem;
use std::panic;
use std::path::Path;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

pub use queue::{FLUSH_LIMIT, QUEUE_LINES, flush, writer_thread_id};
use sink::SINK;

/// The most verbose level this build can log, and its filter if none is given.
const LEVELS: (LevelFilter, &str) = if cfg!(feature = "diagnostics") {
    (LevelFilter::TRACE, "info,velo=debug")
} else {
    (LevelFilter::INFO, "info")
};

/// Starts the log. Later calls change nothing that matters, so tests may each call it.
pub fn init() {
    let (limit, default_filter) = LEVELS;
    let filter = ["VELO_LOG", "RUST_LOG"]
        .iter()
        .find_map(|name| env::var(name).ok())
        .and_then(|filter| EnvFilter::try_new(filter).ok())
        .unwrap_or_else(|| EnvFilter::new(default_filter));
    mirror_to_file();
    let colors = io::stderr().is_terminal();
    SINK.set_colors(colors);
    let lines = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_ansi(colors)
        .with_writer(LineWriter)
        .log_internal_errors(false);
    // Fails if a subscriber is set already, as in the second test of a process.
    let _ = tracing_subscriber::registry()
        .with(limit)
        .with(filter)
        .with(lines)
        .try_init();

    if !switch::on("VELO_LOG_SYNC") {
        queue::start();
    }
    let writer = if queue::running() {
        flush_before_panics();
        "the velo-log thread"
    } else {
        "the thread that logs them (VELO_LOG_SYNC=1)"
    };
    tracing::info!("log: lines written by {writer}");
}

fn mirror_to_file() {
    let Some(file_path) = env::var_os("VELO_LOG_FILE").filter(|file_path| !file_path.is_empty())
    else {
        return;
    };
    let file_path = Path::new(&file_path);
    if let Err(error) = SINK.mirror_to(file_path) {
        eprintln!(
            "logging: cannot open {}: {error}; stderr only",
            file_path.display()
        );
    }
}

/// Puts what was logged up to a panic before the panic's own message.
fn flush_before_panics() {
    let summary = panic::take_hook();
    panic::set_hook(Box::new(move |details| {
        flush(FLUSH_LIMIT);
        summary(details);
    }));
}

struct LineWriter;

impl MakeWriter<'_> for LineWriter {
    type Writer = Line;

    fn make_writer(&self) -> Line {
        Line(Vec::new())
    }
}

/// Collects a line while it is formatted, and sends it off when dropped.
struct Line(Vec<u8>);

impl Write for Line {
    fn write(&mut self, piece: &[u8]) -> io::Result<usize> {
        self.0.write(piece)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            queue::submit(mem::take(&mut self.0));
        }
    }
}
