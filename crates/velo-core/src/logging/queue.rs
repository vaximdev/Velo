//! Hands lines over to the one thread, `velo-log`, that writes them, in order.
//!
//! The queue has room for [`QUEUE_LINES`]. When it is full a line waits for up to [`ROOM_WAIT`]
//! and is then dropped. From then on lines are dropped without a wait, until the writer has
//! worked off half of the queue. The number dropped is logged.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::thread;
use std::thread::Builder;
use std::time::{Duration, Instant};

use super::sink::SINK;

/// How many lines the writer can be behind.
pub const QUEUE_LINES: usize = 8192;

/// The longest [`flush`] takes, whatever it is asked for.
pub const FLUSH_LIMIT: Duration = Duration::from_millis(200);

/// How long a line waits for room.
const ROOM_WAIT: Duration = Duration::from_millis(2);

/// How often the writer looks for dropped lines to report when none arrive.
const IDLE_CHECK: Duration = Duration::from_millis(250);

/// Set once the writer runs. Until then, or if it never does, lines are written directly.
static SENDER: OnceLock<SyncSender<Vec<u8>>> = OnceLock::new();

static TALLY: Tally = Tally {
    accepted: AtomicU64::new(0),
    written: AtomicU64::new(0),
    dropped: AtomicU64::new(0),
    overrun: AtomicBool::new(false),
};

/// The system's id of the writer thread; 0 before it runs.
static WRITER_ID: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static IS_WRITER: Cell<bool> = const { Cell::new(false) };
}

struct Tally {
    /// Lines given to the queue, or about to be.
    accepted: AtomicU64,
    written: AtomicU64,
    /// Lines dropped since the last report.
    dropped: AtomicU64,
    /// Set by a dropped line, cleared when the writer has caught up.
    overrun: AtomicBool,
}

impl Tally {
    fn waiting(&self) -> u64 {
        let accepted = self.accepted.load(SeqCst);
        accepted.saturating_sub(self.written.load(SeqCst))
    }

    fn report_dropped(&self) {
        match self.dropped.swap(0, SeqCst) {
            0 => {}
            dropped => tracing::warn!(
                "log: {dropped} lines dropped, the queue of {QUEUE_LINES} lines was full \
                 (expected 0; VELO_LOG_SYNC=1 writes every line)"
            ),
        }
    }
}

pub(super) fn running() -> bool {
    SENDER.get().is_some()
}

/// Starts the writer, unless it runs.
pub(super) fn start() {
    if running() {
        return;
    }
    let (sender, lines) = sync_channel(QUEUE_LINES);
    let writer = Builder::new().name("velo-log".into());
    if writer.spawn(move || write_all(&lines)).is_ok() {
        let _ = SENDER.set(sender);
    }
}

fn write_all(lines: &Receiver<Vec<u8>>) {
    IS_WRITER.set(true);
    WRITER_ID.store(current_thread_id(), SeqCst);
    loop {
        match lines.recv_timeout(IDLE_CHECK) {
            Ok(text_line) => {
                SINK.write(&text_line);
                TALLY.written.fetch_add(1, SeqCst);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if TALLY.waiting() <= QUEUE_LINES as u64 / 2 {
            TALLY.overrun.store(false, SeqCst);
        }
        TALLY.report_dropped();
    }
}

/// Queues a line, or writes it here if there is no queue.
pub(super) fn submit(text_line: Vec<u8>) {
    let Some(sender) = SENDER.get() else {
        SINK.write(&text_line);
        return;
    };
    // Counted first, so that a flush that starts now waits for it.
    TALLY.accepted.fetch_add(1, SeqCst);
    let Err(rejected) = offer(sender, text_line) else {
        return;
    };
    TALLY.accepted.fetch_sub(1, SeqCst);
    match rejected {
        Refused::NoWriter(text_line) => SINK.write(&text_line),
        Refused::NoRoom => {
            TALLY.dropped.fetch_add(1, SeqCst);
            TALLY.overrun.store(true, SeqCst);
        }
    }
}

enum Refused {
    /// Nobody else will take the line: the writer is gone, or is the one logging.
    NoWriter(Vec<u8>),
    NoRoom,
}

fn offer(sender: &SyncSender<Vec<u8>>, mut text_line: Vec<u8>) -> Result<(), Refused> {
    let mut deadline = None;
    loop {
        text_line = match sender.try_send(text_line) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Disconnected(text_line)) => return Err(Refused::NoWriter(text_line)),
            Err(TrySendError::Full(text_line)) => text_line,
        };
        if IS_WRITER.get() {
            return Err(Refused::NoWriter(text_line));
        }
        let current_time = Instant::now();
        if TALLY.overrun.load(SeqCst)
            || current_time >= *deadline.get_or_insert(current_time + ROOM_WAIT)
        {
            return Err(Refused::NoRoom);
        }
        thread::yield_now();
    }
}

/// Waits until everything logged before this call is written, for `limit` or [`FLUSH_LIMIT`],
/// whichever is shorter. Returns whether it is.
pub fn flush(limit: Duration) -> bool {
    if !running() || IS_WRITER.get() {
        return true;
    }
    TALLY.report_dropped();
    let goal = TALLY.accepted.load(SeqCst);
    let begin = Instant::now();
    while TALLY.written.load(SeqCst) < goal {
        if begin.elapsed() >= limit.min(FLUSH_LIMIT) {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
    SINK.flush_file();
    true
}

/// The system's id of the writer thread, for code that suspends the others.
pub fn writer_thread_id() -> Option<u32> {
    Some(WRITER_ID.load(SeqCst)).filter(|&identifier| identifier != 0)
}

#[cfg(windows)]
fn current_thread_id() -> u32 {
    // SAFETY: takes nothing and cannot fail.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn current_thread_id() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flush_waits_for_the_lines_before_it() {
        start();
        assert!(running());
        let earlier = TALLY.written.load(SeqCst);
        for number in 0..3 {
            submit(format!("logging test line {number}\n").into_bytes());
        }
        assert!(flush(FLUSH_LIMIT));
        assert!(TALLY.written.load(SeqCst) >= earlier + 3);
        assert_eq!(writer_thread_id().is_some(), cfg!(windows));
    }

    #[test]
    fn a_flush_does_not_wait_past_its_limit() {
        let begin = Instant::now();
        flush(Duration::from_secs(60));
        assert!(begin.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_line_is_refused_when_the_queue_is_full_or_gone() {
        let (sender, lines) = sync_channel(1);
        assert!(offer(&sender, b"first".to_vec()).is_ok());
        assert!(matches!(
            offer(&sender, b"second".to_vec()),
            Err(Refused::NoRoom)
        ));
        drop(lines);
        let Err(Refused::NoWriter(text_line)) = offer(&sender, b"third".to_vec()) else {
            panic!("the line should come back");
        };
        assert_eq!(text_line, b"third");
    }
}
