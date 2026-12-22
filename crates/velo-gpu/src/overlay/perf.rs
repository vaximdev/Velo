//! The performance panel, in a corner of the output: the title's frame rate and frame time over
//! the last second (with the rate frame generation presents at, while it runs, in brackets after
//! the title's) and a graph of the last frames' times, the same pair for the slowest hundredth and
//! thousandth of the last minute's frames and for its longest frame, how busy the card is and what
//! a frame copies, the process's and the card's memory (the card's as use / the limit of the kept
//! textures / budget), what of the card's memory each of the layer's pools holds
//! (`crate::hostmem`), and the host pipelines made and being made. F9 (`velo_hle`'s gameinput)
//! goes through its sizes: small (one line painted by [`super::painted`]: the rate, the frame time
//! and the 1 % low), medium (this panel, as text) and off. Shown from the start with
//! `VELO_PERF_OVERLAY` (`mini`, or `1` or `medium`). The settings menu, in the middle, shows
//! beside it.
//!
//! Hidden, a present reads one atomic here (and, at most every 50 ms, F9: [`poll_key`]). Shown, each of the title's frames at the host's present
//! notes its time ([`frame`]), and four times a second the panel is made anew from counts kept
//! elsewhere: atomics, the frame line's per-second figures ([`second`]) and the system's memory
//! queries; no lock of the submission path is taken.

use super::hide_corner;
use super::ingame;
use super::painted;
use crate::dlssfg;
use crate::hdrshot;
use crate::slfg;
use crate::xefg;
use std::env;
use std::process;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use windows::Win32;

/// The panel's size: off, small or medium.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Off = 0,
    Small = 1,
    Medium = 2,
}

impl Size {
    pub fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "off" => Self::Off,
            "mini" | "small" | "compact" => Self::Small,
            "medium" | "expanded" | "detail" | "detailed" | "full" | "1" => Self::Medium,
            _ => Self::Medium,
        }
    }

    pub fn of(number: u32) -> Size {
        match number % 3 {
            1 => Size::Small,
            2 => Size::Medium,
            _ => Size::Off,
        }
    }
}

/// Presses of F9 so far (the size is this modulo 3, [`Size::of`]), with the environment's start
/// size; [`UNREAD`] until the environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// Visual style of the corner FPS monitor: the modern `v0.7.0` pill or the
/// classic `v0.6.3` panel (with frametime graph and raw + FG FPS).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Modern = 0,
    Classic = 1,
}

impl Style {
    pub fn from_setting(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "classic" | "v063" | "v0.6.3" | "legacy" | "1" => Self::Classic,
            _ => Self::Modern,
        }
    }

    pub fn from_choice(choice: u8) -> Self {
        if choice == Self::Classic as u8 {
            Self::Classic
        } else {
            Self::Modern
        }
    }
}

static STYLE: AtomicU8 = AtomicU8::new(u8::MAX);
static SHADER_TOAST: AtomicU8 = AtomicU8::new(u8::MAX);

pub fn style() -> Style {
    let raw_value = STYLE.load(Ordering::Acquire);
    if raw_value != u8::MAX {
        return Style::from_choice(raw_value);
    }
    let begin = Style::from_setting(&env::var("VELO_PERF_OVERLAY_STYLE").unwrap_or_default());
    let _ = STYLE.compare_exchange(u8::MAX, begin as u8, Ordering::AcqRel, Ordering::Acquire);
    Style::from_choice(STYLE.load(Ordering::Acquire))
}

pub fn set_style(following: Style) {
    STYLE.store(following as u8, Ordering::Release);
    if CLASSIC_PINNED.swap(false, Ordering::AcqRel) {
        let _sampler = sampler::lock();
        painted::sized(Size::Off);
        hide_corner();
    }
    ingame::hide_hud(false);
    ingame::set_hud_style(following as u8);
}

pub fn parse_shader_toast(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

pub fn shader_toast() -> bool {
    let raw_value = SHADER_TOAST.load(Ordering::Acquire);
    if raw_value != u8::MAX {
        return raw_value != 0;
    }
    let begin = u8::from(parse_shader_toast(
        env::var("VELO_SHADER_TOAST").ok().as_deref(),
    ));
    let _ = SHADER_TOAST.compare_exchange(u8::MAX, begin, Ordering::AcqRel, Ordering::Acquire);
    SHADER_TOAST.load(Ordering::Acquire) != 0
}

pub fn set_shader_toast(show: bool) {
    SHADER_TOAST.store(u8::from(show), Ordering::Release);
}

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let load_result = TOGGLES.load(Ordering::Acquire);
    if load_result != UNREAD {
        return load_result;
    }
    let begin = match env::var("VELO_PERF_OVERLAY") {
        Ok(value) => Size::from_setting(&value),
        Err(_) => Size::Off,
    };
    let _ = TOGGLES.compare_exchange(UNREAD, begin as u32, Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// The panel's size now.
pub fn size() -> Size {
    Size::of(toggles())
}

/// Whether F9 is held, as last seen.
static HELD: AtomicBool = AtomicBool::new(false);
static CLASSIC_PINNED: AtomicBool = AtomicBool::new(false);

#[inline(never)]
pub fn toggle_classic_pinned() {
    if bench() || ingame::bench() {
        return;
    }
    let pinned = !CLASSIC_PINNED.fetch_xor(true, Ordering::AcqRel);
    ingame::hide_hud(classic_owns_corner());
    set_size(if pinned { Size::Medium } else { Size::Off });
}

/// F9 seen held or not (by the title's input or by [`poll_key`]): a press shows the next size.
#[inline(never)]
pub fn key(retained: bool, shift: bool) {
    if HELD.swap(retained, Ordering::AcqRel) == retained || !retained || bench() || ingame::bench()
    {
        return;
    }
    if shift {
        toggle_classic_pinned();
        return;
    }
    if classic_pinned() {
        toggle_classic_pinned();
    }
    if !ingame::cycle_hud() {
        toggle();
    }
}

fn bench() -> bool {
    static BENCH: OnceLock<bool> = OnceLock::new();
    *BENCH.get_or_init(|| ingame::bench_mode(env::vars()))
}

/// F9 read while the game's window has the focus, at most every [`POLL_EVERY_MS`]: the title does not
/// poll its input at every moment (at the start, while it loads), and a press then was lost. (A
/// press is held for longer than that, and the queries are system calls: not made at each present.)
fn poll_key() {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let current_time = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1;
    let latest = LAST.load(Ordering::Relaxed);
    if latest != 0 && current_time - latest < POLL_EVERY_MS {
        return;
    }
    LAST.store(current_time, Ordering::Relaxed);
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window and the key's state.
    let ours = unsafe {
        let window = foreground_for_legacy_poll();
        !window.is_invalid()
            && GetWindowThreadProcessId(window, Some(&mut pid)) != 0
            && pid == process::id()
    };
    if ours {
        // SAFETY: as above.
        let down = |vk| unsafe { GetAsyncKeyState(vk) < 0 };
        let retained = down(0x78);
        key(
            retained,
            retained && [0x10, 0xA0, 0xA1].into_iter().any(down),
        );
        if !bench() {
            hdrshot::key_state(down(0x7A));
        }
    }
}

#[inline(never)]
fn foreground_for_legacy_poll() -> Win32::Foundation::HWND {
    if bench() {
        Win32::Foundation::HWND::default()
    } else {
        unsafe { Win32::UI::WindowsAndMessaging::GetForegroundWindow() }
    }
}

static YIELDED: AtomicBool = AtomicBool::new(false);

pub fn classic_pinned() -> bool {
    CLASSIC_PINNED.load(Ordering::Acquire)
}

pub(super) fn classic_owns_corner() -> bool {
    classic_pinned()
}

pub(super) fn ingame_owns_corner() -> bool {
    ingame::usable() && !classic_owns_corner()
}

fn yields_to_ingame() -> bool {
    let ingame_usable = ingame_owns_corner();
    if YIELDED.swap(ingame_usable, Ordering::AcqRel) != ingame_usable && ingame_usable {
        let _sampler = sampler::lock();
        painted::sized(Size::Off);
        hide_corner();
    }
    ingame_usable
}

/// The time between two readings of F9 by [`poll_key`].
const POLL_EVERY_MS: u64 = 50;

/// The next size: small, medium, off, and small again.
pub fn toggle() {
    toggles();
    // Under the sampler's lock, so that a panel being made as it is hidden
    // is not shown after.
    let _sampler = sampler::lock();
    let current_time = Size::of(TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1));
    if current_time == Size::Off {
        hide_corner();
    }
    painted::sized(current_time);
}

/// Shows the panel at `size` from now on (the settings menu): as F9 would after enough presses.
pub fn set_size(size: Size) {
    if bench() {
        return;
    }
    let toggles_result = toggles();
    let _sampler = sampler::lock();
    let ahead = (size as u32 + 3 - toggles_result % 3) % 3;
    TOGGLES.store(toggles_result + ahead, Ordering::Release);
    if size == Size::Off {
        hide_corner();
    }
    painted::sized(size);
}

/// Sessions of the panel so far: one more each time it shows after being off, so that its history
/// starts anew then but not from size to size.
fn session(number: u32) -> u32 {
    // Each round of three presses is one session; the start size counts as the first round's.
    number / 3
}

/// Frame generation now: frames shown for each of the title's (0: off), its name, whether it is
/// AMD's (one added to each), and whether Streamline presents the generated frames (our presents
/// then count only the title's).
pub(super) fn generation() -> (u32, &'static str, bool, bool) {
    if xefg::presents() {
        let displayed = xefg::shown_each();
        return if displayed > 1 {
            (displayed, "XeSS", false, true)
        } else {
            (0, "", false, true)
        };
    }
    if slfg::live() {
        let shown_per_frame_result = slfg::shown_per_frame();
        return if shown_per_frame_result > 1 {
            (shown_per_frame_result, "DLSS", false, true)
        } else {
            (0, "", false, true)
        };
    }
    match dlssfg::running() {
        Some(g) => (
            dlssfg::generated_each() + 1,
            g.name(),
            matches!(
                g,
                crate::dlssfg::Generator::Fsr | crate::dlssfg::Generator::Ditto
            ),
            false,
        ),
        None => (0, "", false, false),
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent (NaN too while it is not
/// known), and the megabytes of title memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
#[inline(never)]
pub(crate) fn second(busy_percent: Option<f64>, copied_mb: f64) {
    BUSY.store(
        (busy_percent.unwrap_or(f64::NAN) as f32).to_bits(),
        Ordering::Relaxed,
    );
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

pub(crate) fn busy_share() -> Option<f32> {
    let percent = f32::from_bits(BUSY.load(Ordering::Relaxed));
    percent
        .is_finite()
        .then(|| (percent / 100.0).clamp(0.0, 1.0))
}

#[inline(never)]
pub(crate) fn frame() {
    poll_key();
    if bench() || !yields_to_ingame() {
        sampler::frame();
    }
}

/// Frame times (ms) for the 1% low, 0.1% low, and longest frame. Both F9
/// panels use the mean duration of the slowest fraction of title frames.
pub(super) fn frame_lows(times: impl ExactSizeIterator<Item = f32>) -> Option<[f32; 3]> {
    let total = times.len();
    if total < 100 {
        return None;
    }
    let mut samples: Vec<_> = times.collect();
    let single = total.div_ceil(100);
    let tenth = total.div_ceil(1000);
    let descending = |amount: &f32, this_amount: &f32| this_amount.total_cmp(amount);
    samples.select_nth_unstable_by(single - 1, descending);
    let tail = &mut samples[..single];
    tail.sort_unstable_by(descending);
    Some([
        tail.iter().sum::<f32>() / single as f32,
        tail[..tenth].iter().sum::<f32>() / tenth as f32,
        tail[0],
    ])
}

#[cfg(test)]
#[test]
fn frame_lows_match_the_sorted_tail_across_cutoffs_and_ties() {
    for item in [0usize, 99, 100, 101, 200, 999, 1000, 1001, 3600] {
        let mut times: Vec<_> = (0..item)
            .map(|index| (index * 37 % 53 + 5) as f32)
            .collect();
        let actual = frame_lows(times.iter().copied());
        if item < 100 {
            assert_eq!(actual, None);
            continue;
        }
        times.sort_by(|first, second| second.total_cmp(first));
        let mean = |number: usize| times[..number].iter().sum::<f32>() / number as f32;
        assert_eq!(
            actual,
            Some([
                mean(item.div_ceil(100)),
                mean(item.div_ceil(1000)),
                times[0]
            ])
        );
    }
}

#[cfg(test)]
#[test]
fn perf_style_and_shader_toast_parsers_honor_aliases_and_defaults() {
    for classic in ["classic", "CLASSIC", "v063", "v0.6.3", "legacy", "1"] {
        assert_eq!(Style::from_setting(classic), Style::Classic, "{classic:?}");
    }
    for modern in ["", "modern", "default", "0", "unknown"] {
        assert_eq!(Style::from_setting(modern), Style::Modern, "{modern:?}");
    }
    assert!(parse_shader_toast(None));
    for enabled in ["", "1", "true", "on", "yes"] {
        assert!(parse_shader_toast(Some(enabled)), "{enabled:?}");
    }
    for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
        assert!(!parse_shader_toast(Some(off)), "{off:?}");
    }
    set_shader_toast(false);
    assert!(!shader_toast());
    set_shader_toast(true);
    assert!(shader_toast());
}

mod sampler {
    use super::super::painted;
    use super::super::show_in_corner;
    use crate::cardmem;
    use crate::framewarp;
    use crate::host;
    use crate::hostmem;
    use crate::pipeline;
    use std::cmp::Reverse;
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};
    use velo_core::i18n;

    use super::super::{Band, Panel, Row, Span, Tone};
    use super::{BUSY, COPIED, Ordering, PRESENTS, Size, TOGGLES, session, toggles};
    use crate::hostmem::{Place, Pool};

    /// The panel's width in characters with English labels: its values are
    /// laid against it, and [`Panel::fit`] widens the panel when a
    /// translated label needs more. The graph has a bar for each three
    /// pixels of the width before scaling ([`graph`] frames).
    const COLUMNS: u16 = 30;
    /// The frames the graph has bars for at a panel `columns` wide.
    fn graph(columns: u16) -> usize {
        usize::from(columns) * 4
    }
    /// How often the panel is made anew.
    const REFRESH: Duration = Duration::from_millis(250);
    /// The frames the rate and the time are of: the last second's.
    const RATE_OVER_MS: f32 = 1000.0;
    /// The frames the lows and the longest frame are of: the last minute's.
    const LOWS_OVER_MS: f32 = 60_000.0;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 5;

    /// What the panel is made from, kept while it shows.
    pub(super) struct Sampler {
        /// The [`session`] it was started in: shown again, it starts anew.
        session: u32,
        last: Instant,
        /// The last frames' times, milliseconds, oldest first.
        times: VecDeque<f32>,
        /// The times of the last [`LOWS_OVER_MS`] of frames, oldest first,
        /// and their sum.
        minute: VecDeque<f32>,
        minute_ms: f32,
        refreshed: Option<Instant>,
        /// The presents' count at the last refreshes, oldest first.
        presents: VecDeque<(Instant, u64)>,
        /// The widest the panel was made while it shows: it does not
        /// narrow again as a row comes and goes or a figure loses a digit,
        /// which would move every value at the refresh.
        columns: u16,
    }

    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path).
    #[inline(never)]
    pub(crate) fn frame() {
        let size = Size::of(toggles());
        if size == Size::Off {
            return;
        }
        if size == Size::Small {
            // (The small panel is painted: its record is `painted`'s.)
            painted::frame(PRESENTS.load(Ordering::Relaxed));
            return;
        }
        let mut retained = lock();
        let load_result = TOGGLES.load(Ordering::Acquire);
        if Size::of(load_result) != Size::Medium {
            return;
        }
        let current_time = Instant::now();
        if retained
            .as_ref()
            .is_none_or(|this_retained| this_retained.session != session(load_result))
        {
            *retained = Some(Sampler {
                session: session(load_result),
                last: current_time,
                times: VecDeque::with_capacity(graph(COLUMNS) + 1),
                minute: VecDeque::new(),
                minute_ms: 0.0,
                refreshed: None,
                presents: VecDeque::with_capacity(PRESENT_SAMPLES + 1),
                columns: COLUMNS,
            });
        }
        let this_retained = retained.as_mut().expect("made above");
        if this_retained.refreshed.is_some() {
            let millis = current_time
                .duration_since(this_retained.last)
                .as_secs_f32()
                * 1000.0;
            this_retained.times.push_back(millis);
            while this_retained.times.len() > graph(this_retained.columns) {
                this_retained.times.pop_front();
            }
            this_retained.minute.push_back(millis);
            this_retained.minute_ms += millis;
            while this_retained.minute.len() > 1
                && this_retained.minute_ms - this_retained.minute[0] >= LOWS_OVER_MS
            {
                this_retained.minute_ms -= this_retained.minute.pop_front().unwrap_or(0.0);
            }
        }
        this_retained.last = current_time;
        if this_retained
            .refreshed
            .is_some_and(|location| current_time.duration_since(location) < REFRESH)
        {
            return;
        }
        this_retained.refreshed = Some(current_time);
        this_retained
            .presents
            .push_back((current_time, PRESENTS.load(Ordering::Relaxed)));
        if this_retained.presents.len() > PRESENT_SAMPLES {
            this_retained.presents.pop_front();
        }
        let panel = this_retained.panel().fit(this_retained.columns);
        this_retained.columns = panel.columns;
        show_in_corner(panel);
    }

    fn span(column: u16, contents: impl Into<String>, tone: Tone) -> Span {
        Span {
            column,
            text: contents.into(),
            tone,
        }
    }

    /// A span that ends at the panel's right edge.
    fn right(contents: impl Into<String>, tone: Tone) -> Span {
        let contents = contents.into();
        span(
            COLUMNS.saturating_sub(i18n::display_width(&contents) as u16),
            contents,
            tone,
        )
    }

    /// A row of a label at the left and its value at the right.
    fn line(label: &str, value: impl Into<String>, tone: Tone) -> Row {
        Row {
            band: Band::Plain,
            spans: vec![span(0, label, Tone::Dim), right(value, tone)],
        }
    }

    /// A frame time as the rate it makes and itself, in the columns every
    /// such row shares: "<rate> fps  <time> ms", the time with a decimal
    /// under 100 ms.
    fn rate_and_time(millis: f32) -> String {
        let time = if millis < 99.95 {
            format!("{millis:.1}")
        } else {
            format!("{millis:.0}")
        };
        format!("{:>3.0} fps {time:>6} ms", 1000.0 / millis.max(0.001))
    }

    fn gb(raw_bytes: u64) -> f64 {
        raw_bytes as f64 / f64::from(1u32 << 30)
    }

    /// A size as the pools' rows give it: GB with a decimal from 1 GB on,
    /// else MB.
    fn size(raw_bytes: u64) -> String {
        if raw_bytes >= 1 << 30 {
            format!("{:.1} GB", gb(raw_bytes))
        } else {
            format!("{} MB", raw_bytes >> 20)
        }
    }

    /// A pool's colour, distinct from the others' on the panel's dark
    /// ground.
    fn colour(pool: Pool) -> [u8; 3] {
        match pool {
            Pool::Streamed => [86, 156, 255],
            Pool::Textures => [255, 146, 72],
            Pool::Copies => [96, 206, 124],
            Pool::FedHeap => [236, 206, 76],
            Pool::Geometry => [184, 124, 255],
            Pool::RayTracing => [255, 98, 124],
            Pool::Bind => [80, 214, 214],
            Pool::FrameGen => [244, 124, 206],
            Pool::Sharpen => [140, 232, 176],
            Pool::Upload => [168, 196, 92],
            Pool::ReadBack => [204, 164, 126],
            Pool::Diagnostics => [164, 164, 196],
            Pool::AliasPool => [226, 232, 120],
        }
    }

    /// The rate frame generation presents at, in the head.
    const GENERATED: [u8; 3] = [132, 204, 148];

    /// The free space of the layer's heaps, what is under [`ROW_LEAST`]
    /// together, and the card's memory no pool names.
    const FREE: [u8; 3] = [112, 132, 162];
    const OTHER: [u8; 3] = [136, 140, 150];
    const UNNAMED: [u8; 3] = [84, 92, 110];

    /// A pool with less than this on the card has no row of its own.
    const ROW_LEAST: u64 = 64 << 20;

    /// The card's memory by the layer's pools, under the `VRAM` row: a bar
    /// of the pools and the free space of the layer's heaps stacked,
    /// largest first, and the memory no pool names after them, on a scale
    /// whose whole width is the larger of `budget` and `used` (or of what
    /// the pools hold), with a mark at the budget; then, largest first, a
    /// row for each of these of [`ROW_LEAST`] or more, its name in its
    /// colour and its size, with a bar of its share of the same scale
    /// under it; the smaller ones, whatever they are, in one row.
    #[inline(never)]
    fn memory(table_rows: &mut Vec<Row>, allowance: u64, consumed: u64) {
        let now_result = hostmem::now();
        let mut pieces: Vec<(&str, u64, [u8; 3])> = now_result
            .largest(Place::Card)
            .into_iter()
            .map(|(p, raw_bytes)| (p.name(), raw_bytes, colour(p)))
            .collect();
        if now_result.free[Place::Card as usize] > 0 {
            pieces.push((
                i18n::text("perf.heaps_free"),
                now_result.free[Place::Card as usize],
                FREE,
            ));
        }
        pieces.sort_by_key(|&(_, raw_bytes, _)| Reverse(raw_bytes));
        let named = now_result.total(Place::Card);
        let unnamed = consumed.saturating_sub(named);
        let factor = allowance.max(consumed).max(named).max(1);
        let share = |raw_bytes: u64| {
            (u128::from(raw_bytes) * u128::from(u16::MAX) / u128::from(factor)) as u16
        };
        let meter = |pieces: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8| Row {
            band: Band::Meter {
                parts: pieces,
                mark,
                thick,
            },
            spans: Vec::new(),
        };
        let stacked = pieces
            .iter()
            .map(|&(_, raw_bytes, item)| (share(raw_bytes), item))
            .chain([(share(unnamed), UNNAMED)])
            .collect();
        table_rows.push(meter(stacked, Some(share(allowance)), 4));
        if unnamed > 0 {
            let location = pieces
                .iter()
                .position(|piece| piece.1 < unnamed)
                .unwrap_or(pieces.len());
            pieces.insert(
                location,
                (i18n::text("perf.unnamed_vram"), unnamed, UNNAMED),
            );
        }
        let small: u64 = pieces
            .iter()
            .filter(|piece| piece.1 < ROW_LEAST)
            .map(|piece| piece.1)
            .sum();
        pieces.retain(|piece| piece.1 >= ROW_LEAST);
        if small > 0 {
            pieces.push((i18n::text("perf.smaller_pools"), small, OTHER));
        }
        for (name, raw_bytes, c) in pieces {
            // The remainder's name in the panel's dim tone: its colour is
            // dimmer, as its bar's place is.
            let tone = if c == UNNAMED {
                Tone::Dim
            } else {
                Tone::Rgb(c)
            };
            let spans = vec![span(0, name, tone), right(size(raw_bytes), Tone::Text)];
            table_rows.push(Row {
                band: Band::Plain,
                spans,
            });
            table_rows.push(meter(vec![(share(raw_bytes), c)], None, 2));
        }
    }

    impl Sampler {
        #[inline(never)]
        fn panel(&self) -> Panel {
            // The title's frames: the last second's rate, large, and its
            // frame time; after the rate, in brackets, what the swap chain
            // was given while frame generation runs.
            let (mut n, mut running_sum) = (0u32, 0.0f32);
            for &time in self.times.iter().rev() {
                if running_sum >= RATE_OVER_MS {
                    break;
                }
                (n, running_sum) = (n + 1, running_sum + time);
            }
            let (each, _, _, streamline) = super::generation();
            let displayed = if streamline {
                // (Streamline presents the generated frames itself: the title's rate times them.)
                (each > 1 && n > 0)
                    .then(|| f64::from(n) * 1000.0 / f64::from(running_sum) * f64::from(each))
            } else {
                match (self.presents.front(), self.presents.back()) {
                    (Some(&(t0, c0)), Some(&(t1, c1))) if each > 0 && t1 > t0 => {
                        Some((c1 - c0) as f64 / t1.duration_since(t0).as_secs_f64())
                    }
                    _ => None,
                }
            };
            let longest = self.times.iter().copied().fold(0.0f32, f32::max);
            let mut head = Vec::new();
            if n > 0 {
                let rate = format!("{:.0}", n as f32 * 1000.0 / running_sum);
                let mut later = rate.chars().count() as u16 * 2 + 1;
                head.push(span(0, rate, Tone::Heading));
                if let Some(displayed) = displayed {
                    let displayed = format!("({displayed:.0})");
                    let width = displayed.chars().count() as u16;
                    head.push(span(later, displayed, Tone::Rgb(GENERATED)));
                    later += width + 1;
                }
                head.push(span(later, "fps", Tone::Dim));
                head.push(right(
                    format!("{:.1} ms", running_sum / n as f32),
                    Tone::Value,
                ));
            } else {
                head.push(span(0, "-", Tone::Dim));
                head.push(span(3, "fps", Tone::Dim));
            }
            let mut table_rows = vec![Row {
                band: Band::Head,
                spans: head,
            }];
            if let Some(status) = framewarp::status() {
                table_rows.push(Row {
                    band: Band::Plain,
                    spans: vec![span(0, status, Tone::Value)],
                });
            }
            // The frames' times, a bar each, the top of the graph the
            // longest (at least 33.3 ms, a frame at 30 fps); one more than
            // half again as long as the median is a hitch.
            let mut sorted: Vec<f32> = self.times.iter().copied().collect();
            sorted.sort_by(f32::total_cmp);
            let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
            let top = longest.max(1000.0 / 30.0);
            let bars = self
                .times
                .iter()
                .map(|&time| {
                    let tone = if time > 1.5 * median {
                        Tone::Fixed
                    } else {
                        Tone::Value
                    };
                    ((time / top * 255.0).clamp(0.0, 255.0) as u8, tone)
                })
                .collect();
            table_rows.push(Row {
                band: Band::Bars(bars),
                spans: Vec::new(),
            });
            // The last minute's frames: the slowest hundredth and the
            // slowest thousandth of them, each as the mean of those
            // frames' times (at least one frame), and the longest.
            if let Some([single, tenth, longest]) = super::frame_lows(self.minute.iter().copied()) {
                table_rows.push(line(
                    i18n::text("perf.1pct_low"),
                    rate_and_time(single),
                    Tone::Value,
                ));
                table_rows.push(line(
                    i18n::text("perf.01pct_low"),
                    rate_and_time(tenth),
                    Tone::Value,
                ));
                table_rows.push(line(
                    i18n::text("perf.longest"),
                    rate_and_time(longest),
                    Tone::Dim,
                ));
            } else {
                for lookup_key in ["perf.1pct_low", "perf.01pct_low", "perf.longest"] {
                    table_rows.push(line(i18n::text(lookup_key), "-", Tone::Dim));
                }
            }
            // The card's last second, from the frame line.
            let [busy, copied] =
                [&BUSY, &COPIED].map(|item| f32::from_bits(item.load(Ordering::Relaxed)));
            if !copied.is_nan() {
                let busy = if busy.is_nan() {
                    "-".to_owned()
                } else {
                    format!("{busy:.0}%")
                };
                table_rows.push(line(
                    "GPU",
                    format!("{busy}  {copied:.0} MB/frame"),
                    Tone::Value,
                ));
            }
            // Memory: the process's committed private memory, labelled
            // Commit, not RAM: it counts pages committed whether in the PC's
            // physical memory or not, so it reads above the resident figure
            // (`crate::host::private_bytes`: one counter, no walk of the
            // working set on the present thread); the card's own memory in
            // use, the target the layer aims to stay under
            // (`crate::cardmem`) and the budget, then that memory by the
            // layer's pools ([`memory`]); and the PC's memory shared with
            // the card once it is used.
            table_rows.push(line(
                "Commit",
                format!("{:.1} GB", gb(host::private_bytes())),
                Tone::Value,
            ));
            if let Some(g) = host::host().and_then(|value| value.video_memory_groups()) {
                let over = |group: [u64; 4]| {
                    if group[1] > group[0] {
                        Tone::Fixed
                    } else {
                        Tone::Value
                    }
                };
                let target = cardmem::figures().map_or(g[0][0], |value| value.target());
                table_rows.push(line(
                    "VRAM",
                    format!(
                        "{:.1} / {:.1} / {:.1} GB",
                        gb(g[0][1]),
                        gb(target),
                        gb(g[0][0])
                    ),
                    over(g[0]),
                ));
                memory(&mut table_rows, g[0][0], g[0][1]);
                if g[1][1] >= 1 << 29 {
                    table_rows.push(line(
                        i18n::text("perf.shared"),
                        format!("{:.1} / {:.1} GB", gb(g[1][1]), gb(g[1][0])),
                        over(g[1]),
                    ));
                }
            }
            // Host pipelines made and loaded so far; and, while any is being
            // made, those being made now and those queued behind them (the
            // queue's count holds both).
            let [created, loaded, making, waiting] = pipeline::host_counts();
            table_rows.push(line(
                i18n::text("perf.pipelines"),
                format!("{}", created + loaded),
                Tone::Value,
            ));
            if waiting > 0 && super::shader_toast() {
                let queued = waiting.saturating_sub(making);
                table_rows.push(line(
                    i18n::text("perf.compiling"),
                    i18n::format("perf.compiling_detail", &[&making, &queued]),
                    Tone::Fixed,
                ));
            }
            Panel {
                columns: COLUMNS,
                rows: table_rows,
            }
        }
    }
}
