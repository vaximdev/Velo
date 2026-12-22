//! Counts of input's way through the layer, two debug lines per report
//! (`velo_gpu::on_every_report`): the title's reading calls per
//! device and frame, what the gamepad readings it got were (age, how far
//! behind the newest), the poll thread's interval and its host calls, the
//! title's rumble calls, and the time from a change of pad state, as the
//! poll thread reads it, to the title's first read of it and to the
//! presents after.
//!
//! The title reads each pad device's
//! current reading once per input update and walks no pad history, so a
//! pad reading's age is the time since the pad last changed: it measures
//! staleness only while the pad moves. The time since the poll thread last
//! finished (`since poll`) is how old the host state behind any current
//! reading is.

use super::HOST_PACKET_STEPS;
use super::HOST_PACKETS;
use std::collections::VecDeque;
use std::mem;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::thread::ThreadId;
use std::time::Duration;
use velo_gpu::frame;

use super::{DEVICES, PADS, PadState, now};

/// Samples kept per measure and report (the rest are only counted).
const CAP: usize = 1 << 14;
/// Changes followed to their pickup and presents, per device not yet read
/// by the title (a device the title does not read must not push out
/// another's).
const UNREAD: usize = 128;
/// States kept per pad device for matching another pad's (`trails`).
const KEPT: usize = 128;
/// How far back another pad's state is matched (microseconds).
const TRAIL_WINDOW_US: u64 = 10_000_000;
/// Pad devices: host slots and the keyboard's stand-in.
const PAD_DEVICES: usize = PADS + 1;

/// Values (microseconds or counts) since the last report.
#[derive(Default)]
struct Samples {
    values: Vec<u32>,
    count: u64,
    worst: u64,
}

impl Samples {
    fn add(&mut self, value: u64) {
        self.count += 1;
        self.worst = self.worst.max(value);
        if self.values.len() < CAP {
            self.values.push(value.min(u64::from(u32::MAX)) as u32);
        }
    }

    fn add_duration(&mut self, duration: Duration) {
        self.add(duration.as_micros() as u64);
    }

    /// Count, median and worst, and empties it.
    fn take(&mut self) -> (u64, u64, u64) {
        let mut values = mem::take(&mut self.values);
        let median = if values.is_empty() {
            0
        } else {
            let mid = values.len() / 2;
            *values.select_nth_unstable(mid).1 as u64
        };
        let output = (self.count, median, self.worst);
        self.count = 0;
        self.worst = 0;
        output
    }

    /// "median/worst ms" of microsecond samples, or "-" with none.
    fn ms(&mut self) -> String {
        match self.take() {
            (0, ..) => "-".into(),
            (_, median, worst) => format!("{:.1}/{:.1}", median as f64 / 1e3, worst as f64 / 1e3),
        }
    }

    /// "median/worst" of plain counts, or "-" with none.
    fn plain(&mut self) -> String {
        match self.take() {
            (0, ..) => "-".into(),
            (_, median, worst) => format!("{median}/{worst}"),
        }
    }
}

/// The reading functions the title may call, by the table's order.
#[derive(Clone, Copy)]
pub(super) enum Call {
    Current = 0,
    Next = 1,
    Previous = 2,
    Temporal = 3,
}
const CALLS: usize = 4;
const CALL_NAMES: [&str; CALLS] = ["current", "next", "previous", "temporal"];

/// One device's calls (slot `DEVICES`: calls naming no device).
#[derive(Default, Clone, Copy)]
struct Calls {
    total: [u64; CALLS],
    /// The frame the counts below are for.
    frame: u64,
    in_frame: [u32; CALLS],
    /// The most in one frame.
    most: [u32; CALLS],
    /// Answers other than a reading: not found, reference too old.
    not_found: u64,
    too_old: u64,
}

impl Calls {
    fn count(&mut self, call: Call, frame: u64) {
        if frame != self.frame {
            self.frame = frame;
            self.in_frame = [0; CALLS];
        }
        let i = call as usize;
        self.total[i] += 1;
        self.in_frame[i] += 1;
        self.most[i] = self.most[i].max(self.in_frame[i]);
    }
}

/// A change of a pad's state the poll thread read, followed to the title's
/// first read of it (or of a newer one) and to the presents after.
struct Change {
    device: usize,
    sequence: u64,
    at: u64,
    frame: u64,
    /// Presents since the change.
    presents: u32,
    /// When the title first read it (or a newer reading): time, frame, and
    /// the presents since.
    picked: Option<(u64, u64, u32)>,
}

#[derive(Default)]
struct Stats {
    calls: [Calls; DEVICES + 1],
    timestamps: u64,
    /// Gamepad readings handed out: now minus their timestamp, and how many
    /// readings the device has had since.
    age: Samples,
    behind: Samples,
    /// At each current gamepad reading handed out: time since the poll
    /// thread last finished.
    since_poll: Samples,
    threads: Vec<ThreadId>,
    /// The poll thread: start to start; its wait for the host lock; the
    /// keyboard's query; XInputGetState on a connected slot, and on an
    /// empty one.
    interval: Samples,
    poll_wait: Samples,
    keys: Samples,
    get_state: Samples,
    get_state_empty: Samples,
    /// Rumble: XInputSetState, and the title's wait for the host lock.
    set_state: Samples,
    rumble_wait: Samples,
    rumbles: u64,
    /// Changes: to the title's first read (time, frames begun), to the next
    /// present (time, frames begun), from the first read to the first and
    /// second present after it.
    followed: VecDeque<Change>,
    to_pickup: Samples,
    to_pickup_frames: Samples,
    to_present: Samples,
    to_present_frames: Samples,
    pickup_to_first: Samples,
    pickup_to_second: Samples,
    /// Pad readings made per pad device, and those no longer followed
    /// because `UNREAD` newer ones of the device were not read yet; each one's recent active states
    /// (a button held or a stick or trigger past a quarter) and when; for
    /// each ordered pair, how long after one pad had a state the other
    /// reached the same: two devices of one controller, one late.
    made: [u64; PAD_DEVICES],
    dropped: [u64; PAD_DEVICES],
    recent: [VecDeque<(PadState, u64)>; PAD_DEVICES],
    trails: [[Samples; PAD_DEVICES]; PAD_DEVICES],
    last_poll_start: u64,
    last_frame: u64,
}

static STATS: LazyLock<Mutex<Stats>> = LazyLock::new(Mutex::default);
/// When the poll thread last finished reading the host, by `now`.
static POLLED: AtomicU64 = AtomicU64::new(0);

fn stats() -> MutexGuard<'static, Stats> {
    STATS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn frame() -> u64 {
    frame::current()
}

/// Whether debug logging is enabled, so input statistics will ever be reported.
#[inline]
fn collecting() -> bool {
    tracing::enabled!(tracing::Level::DEBUG)
}

/// Records a host pad slot's packet-number change and step rise.
pub(super) fn host_packet(slot: usize, steps: u32) {
    if !collecting() {
        return;
    }
    HOST_PACKETS[slot].fetch_add(1, Ordering::Relaxed);
    HOST_PACKET_STEPS[slot].fetch_add(u64::from(steps), Ordering::Relaxed);
}

/// A reading call of the title's on `device` (`None`: none named).
pub(super) fn call(call: Call, device: Option<usize>) {
    if !collecting() {
        return;
    }
    let frame = frame();
    stats().calls[device.unwrap_or(DEVICES).min(DEVICES)].count(call, frame);
}

/// What a reading call answered instead of a reading.
pub(super) fn failed(device: Option<usize>, too_old: bool) {
    if !collecting() {
        return;
    }
    let mut statistics_result = stats();
    let call = &mut statistics_result.calls[device.unwrap_or(DEVICES).min(DEVICES)];
    if too_old {
        call.too_old += 1;
    } else {
        call.not_found += 1;
    }
}

pub(super) fn timestamp() {
    if !collecting() {
        return;
    }
    stats().timestamps += 1;
}

/// A gamepad reading handed out: its device, sequence and timestamp, the
/// device's newest sequence, and whether it was the current reading.
pub(super) fn pad_reading(
    device: usize,
    sequence: u64,
    timestamp: u64,
    newest: u64,
    current: bool,
) {
    if !collecting() {
        return;
    }
    let location = now();
    let frame = frame();
    let me = thread::current().id();
    let mut statistics_result = stats();
    statistics_result
        .age
        .add(location.saturating_sub(timestamp));
    statistics_result
        .behind
        .add(newest.saturating_sub(sequence));
    if !current {
        return;
    }
    statistics_result
        .since_poll
        .add(location.saturating_sub(POLLED.load(Ordering::Relaxed)));
    if statistics_result.threads.len() < 16 && !statistics_result.threads.contains(&me) {
        statistics_result.threads.push(me);
    }
    let this_statistics_result = &mut *statistics_result;
    for item in this_statistics_result.followed.iter_mut() {
        if item.device == device && item.sequence <= sequence && item.picked.is_none() {
            item.picked = Some((location, frame, 0));
            this_statistics_result
                .to_pickup
                .add(location.saturating_sub(item.at));
            this_statistics_result
                .to_pickup_frames
                .add(frame.saturating_sub(item.frame));
        }
    }
}

/// The poll thread begins a poll.
pub(super) fn poll_begins() {
    if !collecting() {
        return;
    }
    let location = now();
    let mut statistics_result = stats();
    if statistics_result.last_poll_start != 0 {
        let interval = location.saturating_sub(statistics_result.last_poll_start);
        statistics_result.interval.add(interval);
    }
    statistics_result.last_poll_start = location;
}

/// The poll thread waited `wait` for the host lock and the keyboard's query
/// took `keys`.
pub(super) fn poll_host(wait: Duration, keys: Duration) {
    if !collecting() {
        return;
    }
    let mut statistics_result = stats();
    statistics_result.poll_wait.add_duration(wait);
    statistics_result.keys.add_duration(keys);
}

/// The poll thread has read the host and recorded what changed.
pub(super) fn polled() {
    if !collecting() {
        return;
    }
    POLLED.store(now(), Ordering::Relaxed);
}

/// One XInputGetState: how long, and whether the slot had a pad.
pub(super) fn get_state(took: Duration, connected: bool) {
    if !collecting() {
        return;
    }
    let mut statistics_result = stats();
    if connected {
        statistics_result.get_state.add_duration(took);
    } else {
        statistics_result.get_state_empty.add_duration(took);
    }
}

/// One XInputSetState.
pub(super) fn set_state(took: Duration) {
    if !collecting() {
        return;
    }
    stats().set_state.add_duration(took);
}

/// The title's rumble call took `wait` (it leaves the levels for the rumble thread).
pub(super) fn rumble(wait: Duration) {
    if !collecting() {
        return;
    }
    let mut statistics_result = stats();
    statistics_result.rumbles += 1;
    statistics_result.rumble_wait.add_duration(wait);
}

/// A state worth matching across devices: not at rest.
fn active(padding_state: &PadState) -> bool {
    padding_state.buttons != 0
        || [
            padding_state.left_trigger,
            padding_state.right_trigger,
            padding_state.left_x,
            padding_state.left_y,
            padding_state.right_x,
            padding_state.right_y,
        ]
        .iter()
        .any(|item| item.abs() > 0.25)
}

/// The same state, to a few hundredths on each axis.
fn same(padding_state: &PadState, this_padding_state: &PadState) -> bool {
    let axes = |p: &PadState| {
        [
            p.left_trigger,
            p.right_trigger,
            p.left_x,
            p.left_y,
            p.right_x,
            p.right_y,
        ]
    };
    padding_state.buttons == this_padding_state.buttons
        && axes(padding_state)
            .iter()
            .zip(axes(this_padding_state))
            .all(|(x, y)| (x - y).abs() < 0.03)
}

/// The poll thread made a gamepad reading: the pad's state changed.
pub(super) fn changed(device: usize, sequence: u64, location: u64, current_state: &PadState) {
    if !collecting() {
        return;
    }
    if device >= PAD_DEVICES {
        return;
    }
    let frame = frame();
    let mut statistics_result = stats();
    {
        statistics_result.made[device] += 1;
        if active(current_state) {
            let this_statistics_result = &mut *statistics_result;
            for another in (0..PAD_DEVICES).filter(|&index| index != device) {
                let located = this_statistics_result.recent[another]
                    .iter()
                    .rev()
                    .take_while(|(_, then)| location.saturating_sub(*then) <= TRAIL_WINDOW_US)
                    .find(|(p, _)| same(p, current_state));
                if let Some((_, then)) = located {
                    this_statistics_result.trails[device][another]
                        .add(location.saturating_sub(*then));
                }
            }
            let recent = &mut this_statistics_result.recent[device];
            if recent.len() == KEPT {
                recent.pop_front();
            }
            recent.push_back((*current_state, location));
        }
    }
    let mut unread = statistics_result
        .followed
        .iter()
        .filter(|this_followed| this_followed.device == device && this_followed.picked.is_none());
    if unread.clone().count() >= UNREAD
        && let Some(oldest) = unread.next().map(|item| item.sequence)
    {
        statistics_result.followed.retain(|this_followed| {
            !(this_followed.device == device && this_followed.sequence == oldest)
        });
        statistics_result.dropped[device] += 1;
    }
    statistics_result.followed.push_back(Change {
        device,
        sequence,
        at: location,
        frame,
        presents: 0,
        picked: None,
    });
}

/// After each present (`velo_gpu::queue::on_present`).
pub(super) fn presented() {
    if !collecting() {
        return;
    }
    let location = now();
    let frame = frame();
    let mut statistics_result = stats();
    let this_statistics_result = &mut *statistics_result;
    for item in this_statistics_result.followed.iter_mut() {
        item.presents += 1;
        if item.presents == 1 {
            this_statistics_result
                .to_present
                .add(location.saturating_sub(item.at));
            this_statistics_result
                .to_present_frames
                .add(frame.saturating_sub(item.frame));
        }
        if let Some((picked, _, n)) = &mut item.picked {
            *n += 1;
            match *n {
                1 => this_statistics_result
                    .pickup_to_first
                    .add(location.saturating_sub(*picked)),
                2 => this_statistics_result
                    .pickup_to_second
                    .add(location.saturating_sub(*picked)),
                _ => {}
            }
        }
    }
    // Done with: read, and its second present after.
    this_statistics_result
        .followed
        .retain(|c| !matches!(c.picked, Some((_, _, n)) if n >= 2));
}

/// The report's line (`velo_gpu::on_every_report`).
pub(super) fn report() {
    if !collecting() {
        return;
    }
    let packets: Vec<u64> = HOST_PACKETS
        .iter()
        .map(|host_packet| host_packet.swap(0, Ordering::Relaxed))
        .collect();
    let steps: Vec<u64> = HOST_PACKET_STEPS
        .iter()
        .map(|host_packet_step| host_packet_step.swap(0, Ordering::Relaxed))
        .collect();
    tracing::debug!(
        "host pads since the last line: packet number changes per slot {packets:?}, its rise per slot {steps:?} \
         (a rise above the changes: several changes of the host's state between two polls); a host pad used since \
         the start: {}",
        super::HOST_PAD_USED.load(std::sync::atomic::Ordering::Relaxed),
    );
    let frame = frame();
    let mut s = stats();
    let s = &mut *s;
    let frames = frame.saturating_sub(s.last_frame).max(1);
    s.last_frame = frame;
    let mut devices = String::new();
    for (index, this_call) in s.calls.iter_mut().enumerate() {
        if this_call.total.iter().all(|&this_total| this_total == 0)
            && this_call.not_found == 0
            && this_call.too_old == 0
        {
            continue;
        }
        let name = if index == DEVICES {
            "none named".to_string()
        } else {
            format!("device {index}")
        };
        let texts: Vec<String> = (0..CALLS)
            .filter(|&this_index| this_call.total[this_index] != 0)
            .map(|this_index| {
                format!(
                    "{} {:.2}/frame (most {})",
                    CALL_NAMES[this_index],
                    this_call.total[this_index] as f64 / frames as f64,
                    this_call.most[this_index]
                )
            })
            .collect();
        devices.push_str(&format!(
            "; {name}: {}, not found {}, reference too old {}",
            texts.join(", "),
            this_call.not_found,
            this_call.too_old
        ));
        let frame = this_call.frame;
        *this_call = Calls {
            frame,
            ..Calls::default()
        };
    }
    let threads = mem::take(&mut s.threads).len();
    let mut made = Vec::new();
    for index in 0..PAD_DEVICES {
        let (n, discarded) = (
            mem::take(&mut s.made[index]),
            mem::take(&mut s.dropped[index]),
        );
        if n != 0 || discarded != 0 {
            let unread = s
                .followed
                .iter()
                .filter(|this_followed| {
                    this_followed.device == index && this_followed.picked.is_none()
                })
                .count();
            made.push(format!(
                "device {index} {n} ({unread} not read by the title yet, {discarded} no longer followed)"
            ));
        }
    }
    let mut trails = Vec::new();
    for (late, table_row) in s.trails.iter_mut().enumerate() {
        for (early, t) in table_row.iter_mut().enumerate() {
            let this_count = t.count;
            if this_count != 0 {
                trails.push(format!(
                    "device {late} after device {early} {} ms ({this_count})",
                    t.ms()
                ));
            }
        }
    }
    let empty_calls = s.get_state_empty.count;
    tracing::debug!(
        "input over {frames} frames: reading calls{devices}{}; GetCurrentTimestamp {}; gamepad readings \
         handed out: age {} ms, readings behind the newest {}, since the poll thread last read the host {} ms \
         (median/worst; current readings from {threads} threads); poll thread: interval {} ms, its wait for \
         the host lock {} ms, keyboard query {} ms, XInputGetState {} ms on a pad, {} on an empty slot on a thread of its own ({} calls); \
         rumble: {:.2} calls/frame, XInputSetState {} ms on the rumble thread, the call itself {} ms; pad changes by device: \
         {}; the same active state reached by another pad later: {}; from a change: to the title's first read {} ms ({} frames \
         begun), to the next present {} ms ({} frames begun), the first read to the first present after it {} ms, \
         to the second {} ms",
        if devices.is_empty() { ": none" } else { "" },
        std::mem::take(&mut s.timestamps),
        s.age.ms(),
        s.behind.plain(),
        s.since_poll.ms(),
        s.interval.ms(),
        s.poll_wait.ms(),
        s.keys.ms(),
        s.get_state.ms(),
        s.get_state_empty.ms(),
        empty_calls,
        std::mem::take(&mut s.rumbles) as f64 / frames as f64,
        s.set_state.ms(),
        s.rumble_wait.ms(),
        if made.is_empty() {
            "none".into()
        } else {
            made.join(", ")
        },
        if trails.is_empty() {
            "none".into()
        } else {
            trails.join(", ")
        },
        s.to_pickup.ms(),
        s.to_pickup_frames.plain(),
        s.to_present.ms(),
        s.to_present_frames.plain(),
        s.pickup_to_first.ms(),
        s.pickup_to_second.ms(),
    );
}

#[cfg(test)]
mod tests {
    use super::super::HOST_PACKET_STEPS;
    use super::super::HOST_PACKETS;
    use std::array;
    use std::fmt;
    use std::sync::Arc;

    use tracing::span::{Attributes, Id, Record};

    use super::*;

    struct Lines(Arc<Mutex<Vec<String>>>, tracing::Level);

    impl tracing::Subscriber for Lines {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= self.1
        }

        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }

        fn record(&self, _: &Id, _: &Record<'_>) {}

        fn record_follows_from(&self, _: &Id, _: &Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct Text(String);
            impl tracing::field::Visit for Text {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut contents = Text(String::new());
            event.record(&mut contents);
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(contents.0);
        }

        fn enter(&self, _: &Id) {}

        fn exit(&self, _: &Id) {}
    }

    fn serial() -> MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[derive(Debug, PartialEq)]
    struct Snapshot {
        calls: [([u64; CALLS], u64, [u32; CALLS], [u32; CALLS], u64, u64); DEVICES + 1],
        timestamps: u64,
        age: u64,
        behind: u64,
        since_poll: u64,
        threads: usize,
        interval: u64,
        poll_wait: u64,
        keys: u64,
        get_state: u64,
        get_state_empty: u64,
        set_state: u64,
        rumble_wait: u64,
        rumbles: u64,
        followed: usize,
        to_pickup: u64,
        to_pickup_frames: u64,
        to_present: u64,
        to_present_frames: u64,
        pickup_to_first: u64,
        pickup_to_second: u64,
        made: [u64; PAD_DEVICES],
        dropped: [u64; PAD_DEVICES],
        recent: [usize; PAD_DEVICES],
        trails: [[u64; PAD_DEVICES]; PAD_DEVICES],
        last_poll_start: u64,
        last_frame: u64,
        polled: u64,
        host_packets: [u64; PADS],
        host_packet_steps: [u64; PADS],
    }

    impl Snapshot {
        fn capture() -> Self {
            let statistics_result = stats();
            Self {
                calls: array::from_fn(|i| {
                    let call = statistics_result.calls[i];
                    (
                        call.total,
                        call.frame,
                        call.in_frame,
                        call.most,
                        call.not_found,
                        call.too_old,
                    )
                }),
                timestamps: statistics_result.timestamps,
                age: statistics_result.age.count,
                behind: statistics_result.behind.count,
                since_poll: statistics_result.since_poll.count,
                threads: statistics_result.threads.len(),
                interval: statistics_result.interval.count,
                poll_wait: statistics_result.poll_wait.count,
                keys: statistics_result.keys.count,
                get_state: statistics_result.get_state.count,
                get_state_empty: statistics_result.get_state_empty.count,
                set_state: statistics_result.set_state.count,
                rumble_wait: statistics_result.rumble_wait.count,
                rumbles: statistics_result.rumbles,
                followed: statistics_result.followed.len(),
                to_pickup: statistics_result.to_pickup.count,
                to_pickup_frames: statistics_result.to_pickup_frames.count,
                to_present: statistics_result.to_present.count,
                to_present_frames: statistics_result.to_present_frames.count,
                pickup_to_first: statistics_result.pickup_to_first.count,
                pickup_to_second: statistics_result.pickup_to_second.count,
                made: statistics_result.made,
                dropped: statistics_result.dropped,
                recent: array::from_fn(|i| statistics_result.recent[i].len()),
                trails: array::from_fn(|i| {
                    array::from_fn(|j| statistics_result.trails[i][j].count)
                }),
                last_poll_start: statistics_result.last_poll_start,
                last_frame: statistics_result.last_frame,
                polled: POLLED.load(Ordering::Relaxed),
                host_packets: array::from_fn(|i| HOST_PACKETS[i].load(Ordering::Relaxed)),
                host_packet_steps: array::from_fn(|i| HOST_PACKET_STEPS[i].load(Ordering::Relaxed)),
            }
        }
    }

    #[test]
    fn info_level_skips_stats_collection_and_report_without_panicking() {
        let _serial = serial();
        let earlier = Snapshot::capture();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let active_padding = PadState {
            buttons: 1,
            ..Default::default()
        };
        let idle_padding = PadState::default();

        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::INFO), || {
            assert!(!collecting());
            let mut packets = super::super::Packets::default();
            packets.read(0, 1, 0, &idle_padding);
            packets.read(0, 4, 0, &idle_padding);
            poll_begins();
            poll_begins();
            poll_host(Duration::from_millis(1), Duration::from_millis(2));
            polled();
            get_state(Duration::from_millis(3), true);
            get_state(Duration::from_millis(4), false);
            set_state(Duration::from_millis(5));
            rumble(Duration::from_millis(6));
            call(Call::Current, Some(0));
            failed(Some(0), false);
            failed(Some(0), true);
            timestamp();
            changed(0, 900, 100, &active_padding);
            pad_reading(0, 900, 50, 900, true);
            presented();
            report();
        });

        assert!(
            lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        );
        assert_eq!(Snapshot::capture(), earlier);
    }

    #[test]
    fn debug_level_collects_stats_and_emits_report_lines() {
        let _serial = serial();
        for host_packet in &HOST_PACKETS {
            host_packet.store(0, Ordering::Relaxed);
        }
        for host_packet_step in &HOST_PACKET_STEPS {
            host_packet_step.store(0, Ordering::Relaxed);
        }
        let lines = Arc::new(Mutex::new(Vec::new()));
        let active_padding = PadState {
            buttons: 1,
            ..Default::default()
        };
        let idle_padding = PadState::default();

        tracing::subscriber::with_default(Lines(lines.clone(), tracing::Level::DEBUG), || {
            assert!(collecting());
            let mut packets = super::super::Packets::default();
            packets.read(0, 10, 0, &idle_padding);
            packets.read(0, 13, 0, &idle_padding);
            poll_begins();
            poll_begins();
            poll_host(Duration::from_millis(1), Duration::from_millis(2));
            polled();
            get_state(Duration::from_millis(3), true);
            get_state(Duration::from_millis(4), false);
            set_state(Duration::from_millis(5));
            rumble(Duration::from_millis(6));
            call(Call::Current, Some(0));
            failed(Some(0), false);
            timestamp();
            let change_at = now().saturating_sub(1_000);
            changed(0, 1, change_at, &active_padding);
            pad_reading(0, 1, change_at, 1, true);
            presented();
            presented();
            report();
        });

        let lines = lines.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(lines.len(), 2, "{lines:#?}");
        assert!(
            lines[0].starts_with("host pads since the last line: "),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("packet number changes per slot [2,"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("its rise per slot [3,"), "{}", lines[0]);
        assert!(lines[1].starts_with("input over "), "{}", lines[1]);
        assert!(
            lines[1].contains(
                "device 0: current 1.00/frame (most 1), not found 1, reference too old 0"
            ),
            "{}",
            lines[1]
        );
        assert!(lines[1].contains("GetCurrentTimestamp 1;"), "{}", lines[1]);
        assert!(
            lines[1].contains("pad changes by device: device 0 1 (0 not read by the title yet, 0 no longer followed);"),
            "{}",
            lines[1]
        );
        assert!(
            lines[1].contains("from a change: to the title's first read "),
            "{}",
            lines[1]
        );
    }
}
