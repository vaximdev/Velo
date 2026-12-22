//! Scripted gamepad input, `VELO_INPUT_SCRIPT=<path>`: timed steps that
//! press host pad slot 0's buttons, sticks and triggers, for runs nobody
//! plays. Slot 0 is then always connected: the script's state on top of the
//! host pad there (buttons added, a stick or trigger the script sets taking
//! its value), or the script's alone with none there. The steps run in the
//! poll thread, so a reading is made per change of the merged state.
//!
//! One step a line, `#` starts a comment:
//!
//! ```text
//! <when> <what>
//! <when>: <seconds>s since the process started | f<frame> (frames begun)
//! <what>: press <button> [<ms>]   down, held <ms> (150), up
//!         down <button> | up <button>
//!         stick <l|r> <x> <y>     -1 to 1, up positive; held until the
//!                                 next; 0 0 hands it back to the host
//!         trigger <l|r> <v>       0 to 1; 0 hands it back to the host
//! ```
//!
//! Buttons: A, B, X, Y, MENU, VIEW, UP, DOWN, LEFT, RIGHT, LEFT_SHOULDER,
//! RIGHT_SHOULDER, LEFT_STICK, RIGHT_STICK (any case). Each step happens
//! once, at the first poll at or after its moment; steps due at the same
//! poll happen in file order. A bad line refuses the whole script.

use super::KeyState;
use super::PadConnection;
use super::Rumbler;
use std::env;
use std::fmt;
use std::fs;
use std::mem;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use velo_gpu::frame;

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, Source, UP, VIEW, X, Y,
};

const BUTTONS: [(&str, u32); 14] = [
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("MENU", MENU),
    ("VIEW", VIEW),
    ("UP", UP),
    ("DOWN", DOWN),
    ("LEFT", LEFT),
    ("RIGHT", RIGHT),
    ("LEFT_SHOULDER", LEFT_SHOULDER),
    ("RIGHT_SHOULDER", RIGHT_SHOULDER),
    ("LEFT_STICK", LEFT_STICK),
    ("RIGHT_STICK", RIGHT_STICK),
];

const PRESS: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    Seconds(Duration),
    Frame(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Press(u32, Duration),
    Down(u32),
    Up(u32),
    /// Left (0) or right (1), x, y.
    Stick(usize, f32, f32),
    Trigger(usize, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    when: When,
    what: What,
}

fn button_name(bit: u32) -> &'static str {
    BUTTONS
        .iter()
        .find(|button| button.1 == bit)
        .map_or("?", |buttons| buttons.0)
}

fn side_name(side: usize) -> &'static str {
    if side == 0 { "l" } else { "r" }
}

impl fmt::Display for What {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            What::Press(b, retained) => write!(
                formatter,
                "press {} {} ms",
                button_name(b),
                retained.as_millis()
            ),
            What::Down(this_down) => write!(formatter, "down {}", button_name(this_down)),
            What::Up(b) => write!(formatter, "up {}", button_name(b)),
            What::Stick(s, x, y) => write!(formatter, "stick {} {x} {y}", side_name(s)),
            What::Trigger(s, v) => write!(formatter, "trigger {} {v}", side_name(s)),
        }
    }
}

fn when(data_word: &str) -> Result<When, String> {
    if let Some(frame) = data_word.strip_prefix('f') {
        frame
            .parse()
            .map(When::Frame)
            .map_err(|_| format!("bad frame `{data_word}`"))
    } else if let Some(seconds) = data_word.strip_suffix('s') {
        seconds
            .parse::<f64>()
            .ok()
            .filter(|item| *item >= 0.0)
            .and_then(|value| Duration::try_from_secs_f64(value).ok())
            .map(When::Seconds)
            .ok_or_else(|| format!("bad time `{data_word}`"))
    } else {
        Err(format!(
            "`{data_word}` is no time (`<seconds>s` or `f<frame>`)"
        ))
    }
}

fn button(data_word: &str) -> Result<u32, String> {
    BUTTONS
        .iter()
        .find(|this_button| this_button.0.eq_ignore_ascii_case(data_word))
        .map(|this_button| this_button.1)
        .ok_or_else(|| format!("unknown button `{data_word}`"))
}

fn side(data_word: &str) -> Result<usize, String> {
    match data_word {
        "l" | "L" => Ok(0),
        "r" | "R" => Ok(1),
        _ => Err(format!("`{data_word}` is neither l nor r")),
    }
}

fn level(data_word: &str, low: f32) -> Result<f32, String> {
    data_word
        .parse::<f32>()
        .ok()
        .filter(|item| (low..=1.0).contains(item))
        .ok_or_else(|| format!("`{data_word}` is not a number from {low} to 1"))
}

fn what(data_words: &[&str]) -> Result<What, String> {
    Ok(match data_words {
        ["press", b] => What::Press(button(b)?, PRESS),
        ["press", b, millis] => {
            let millis = millis
                .parse::<u64>()
                .ok()
                .filter(|&millis| millis > 0)
                .ok_or_else(|| format!("`{millis}` is no hold in milliseconds"))?;
            What::Press(button(b)?, Duration::from_millis(millis))
        }
        ["down", b] => What::Down(button(b)?),
        ["up", b] => What::Up(button(b)?),
        ["stick", s, x, y] => What::Stick(side(s)?, level(x, -1.0)?, level(y, -1.0)?),
        ["trigger", s, v] => What::Trigger(side(s)?, level(v, 0.0)?),
        _ => return Err("not a step (press, down, up, stick, trigger)".into()),
    })
}

/// The steps of a script, or the first bad line (from 1) and what is wrong.
/// A UTF-8 byte order mark before the first line is skipped.
fn parse(contents: &str) -> Result<Vec<Step>, (usize, String)> {
    let mut steps = Vec::new();
    for (index, text_line) in contents.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let text_line = text_line.split('#').next().unwrap_or_default();
        let data_words: Vec<&str> = text_line.split_whitespace().collect();
        let Some((first, remainder)) = data_words.split_first() else {
            continue;
        };
        let step = when(first).and_then(|when| {
            what(remainder).map(|subject| Step {
                when,
                what: subject,
            })
        });
        steps.push(step.map_err(|error| (index + 1, error))?);
    }
    Ok(steps)
}

#[cfg(test)]
mod parse_tests {
    use super::{What, When, X, parse};
    use std::time::Duration;

    /// PowerShell 5's `-Encoding UTF8` and Notepad's "UTF-8 with BOM" start the file
    /// with a byte order mark; the first step is still read.
    #[test]
    fn a_byte_order_mark_does_not_refuse_the_script() {
        let steps = parse("\u{FEFF}1s press X\r\nf10 down X\r\n").expect("the script is read");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].when, When::Seconds(Duration::from_secs(1)));
        assert_eq!(steps[0].what, What::Press(X, Duration::from_millis(150)));
        assert_eq!(steps[1].when, When::Frame(10));
        // A bad line is still named by its number.
        assert_eq!(parse("\u{FEFF}1s press X\nnope\n").unwrap_err().0, 2);
    }
}

/// The host's input with the script's pad on host slot 0.
fn anchor_post_compile(contents: Option<&str>) -> bool {
    contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "gameplay" | "post_compile"
        )
    })
}

fn parse_isolation(contents: Option<&str>) -> bool {
    contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}

/// Parses `VELO_BENCH_LOCK_PHYSICAL_INPUT` (`1`/`true`/`on`/`yes`).
pub(super) fn parse_bench_lock(contents: Option<&str>) -> bool {
    parse_isolation(contents)
}

static PHYSICAL_LOCKED: OnceLock<bool> = OnceLock::new();
static SCRIPT_ISOLATION_ACTIVE: AtomicBool = AtomicBool::new(false);

/// True when `VELO_BENCH_LOCK_PHYSICAL_INPUT=1` is set so ALL physical host
/// controllers (XInput/SDL/HID), keyboard keys, and mouse/raw deltas are
/// neutralized at ingress — even when NO `VELO_INPUT_SCRIPT` is active.
/// Cached once in `OnceLock` so normal play pays zero env lookups on hot paths.
pub(crate) fn physical_input_locked() -> bool {
    *PHYSICAL_LOCKED.get_or_init(|| {
        parse_bench_lock(env::var("VELO_BENCH_LOCK_PHYSICAL_INPUT").ok().as_deref())
    })
}

/// True when physical host input is currently isolated from the title
/// (either `VELO_BENCH_LOCK_PHYSICAL_INPUT=1`, or a valid parsed script loaded
/// with `VELO_INPUT_SCRIPT_ISOLATE_HOST_PAD=1`).
pub(super) fn host_input_isolated() -> bool {
    physical_input_locked() || SCRIPT_ISOLATION_ACTIVE.load(Ordering::Acquire)
}

/// Synthetic neutral slot-0-only source used when `VELO_BENCH_LOCK_PHYSICAL_INPUT=1`
/// is active without a `.script` file: exposes an idle neutral pad on slot 0,
/// disconnects slots 1..3, suppresses all host keys, and silences rumble.
pub(super) struct LockedNeutralPad;

impl Source for LockedNeutralPad {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        (slot == 0).then(PadState::default)
    }
    fn keys(&mut self) -> Vec<KeyState> {
        Vec::new()
    }
    fn rumbler(&self) -> Rumbler {
        Box::new(|_, _, _| {})
    }
}

struct Scripted {
    host: Box<dyn Source>,
    isolated: bool,
    started: Option<Instant>,
    /// Steps still to happen, in file order.
    pending: Vec<Step>,
    buttons: u32,
    /// A press's release: when, and the button.
    releases: Vec<(Instant, u32)>,
    sticks: [Option<(f32, f32)>; 2],
    triggers: [Option<f32>; 2],
    /// Tracks whether the right stick (`s == 1`) is currently deflected for pan telemetry.
    right_stick_active: bool,
}

impl Scripted {
    /// Brings the script up to now: releases first, so a press made in this
    /// poll is seen down by at least one reading.
    fn advance(&mut self) {
        let current_time = Instant::now();
        let buttons = &mut self.buttons;
        self.releases.retain(|&(location, bit)| {
            let due = location <= current_time;
            if due {
                *buttons &= !bit;
            }
            !due
        });
        if self.pending.is_empty() {
            return;
        }
        let Some(started) = self.started.or_else(|| {
            if !velo_gpu::gameplay_ready() {
                return None;
            }
            let anchor_instant = velo_gpu::gameplay_t0_instant().unwrap_or(current_time);
            tracing::info!(
                frame = velo_gpu::frame::current(),
                gameplay_t0_qpc = velo_gpu::gameplay_t0_qpc().unwrap_or(0),
                "input script: anchored at post-compile gameplay"
            );
            self.started = Some(anchor_instant);
            Some(anchor_instant)
        }) else {
            return;
        };
        let elapsed = current_time.saturating_duration_since(started);
        let frame = frame::current();
        let due = |this_step: &Step| match this_step.when {
            When::Seconds(seconds) => elapsed >= seconds,
            When::Frame(location) => frame >= location,
        };
        let (due, left): (Vec<Step>, Vec<Step>) =
            mem::take(&mut self.pending).into_iter().partition(due);
        self.pending = left;
        for step in due {
            tracing::debug!(
                "input script: frame {frame}, {:.1} s: {}",
                elapsed.as_secs_f64(),
                step.what
            );
            // A button's latest step decides when it goes up: a release an
            // earlier press left pending is dropped.
            match step.what {
                What::Press(bit, retained) => {
                    self.buttons |= bit;
                    self.releases.retain(|&(_, item)| item != bit);
                    self.releases.push((current_time + retained, bit));
                    velo_gpu::record_bench_input_activity(false, false);
                }
                What::Down(bit) => {
                    self.buttons |= bit;
                    self.releases.retain(|&(_, item)| item != bit);
                    velo_gpu::record_bench_input_activity(false, false);
                }
                What::Up(bit) => {
                    self.buttons &= !bit;
                    self.releases.retain(|&(_, item)| item != bit);
                    velo_gpu::record_bench_input_activity(false, false);
                }
                What::Stick(s, x, y) => {
                    let moving = x != 0.0 || y != 0.0;
                    let (pan_motion, pan_release) = if s == 1 {
                        let was_active = self.right_stick_active;
                        self.right_stick_active = moving;
                        (moving && !was_active, !moving && was_active)
                    } else {
                        (false, false)
                    };
                    self.sticks[s] = (self.isolated || moving).then_some((x, y));
                    velo_gpu::record_bench_input_activity(pan_motion, pan_release);
                }
                What::Trigger(s, v) => {
                    self.triggers[s] = (self.isolated || v != 0.0).then_some(v);
                    velo_gpu::record_bench_input_activity(false, false);
                }
            }
        }
    }

    /// The host pad with the script's state on top.
    fn over(&self, padding: PadState) -> PadState {
        let [(left_x, left_y), (right_x, right_y)] = [
            self.sticks[0].unwrap_or((padding.left_x, padding.left_y)),
            self.sticks[1].unwrap_or((padding.right_x, padding.right_y)),
        ];
        PadState {
            buttons: padding.buttons | self.buttons,
            left_trigger: self.triggers[0].unwrap_or(padding.left_trigger),
            right_trigger: self.triggers[1].unwrap_or(padding.right_trigger),
            left_x,
            left_y,
            right_x,
            right_y,
        }
    }
}

impl Source for Scripted {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        if self.isolated {
            if slot != 0 {
                return None;
            }
            self.advance();
            return Some(self.over(PadState::default()));
        }
        let host = self.host.pad(slot);
        if slot != 0 {
            return host;
        }
        self.advance();
        Some(self.over(host.unwrap_or_default()))
    }
    fn keys(&mut self) -> Vec<KeyState> {
        if self.isolated {
            Vec::new()
        } else {
            self.host.keys()
        }
    }
    fn connection(&self, slot: usize) -> PadConnection {
        if self.isolated || slot == 0 {
            PadConnection::Synthetic
        } else {
            self.host.connection(slot)
        }
    }
    fn rumbler(&self) -> Rumbler {
        if self.isolated {
            Box::new(|_, _, _| {})
        } else {
            self.host.rumbler()
        }
    }
}

/// When the process was created; the script's seconds count from it.
fn process_start() -> Instant {
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: our own process and four valid out pointers.
    let succeeded = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let current_time = Instant::now();
    // FILETIME: 100 ns units since 1601, 11,644,473,600 s before 1970.
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    let created = Duration::from_nanos(created.saturating_mul(100));
    let since_1601 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        + Duration::from_secs(11_644_473_600);
    let begin = since_1601
        .checked_sub(created)
        .filter(|_| succeeded != 0 && created != Duration::ZERO)
        .and_then(|age| current_time.checked_sub(age));
    match begin {
        Some(begin) => begin,
        None => {
            tracing::warn!("input script: no process start time; seconds count from now");
            current_time
        }
    }
}

/// Initializes the input source cleanly: reads and validates `VELO_INPUT_SCRIPT`
/// BEFORE choosing between the real host source and `NullHost`, so an invalid script
/// under script-only isolation never disconnects physical pads, while valid isolated
/// scripts and `VELO_BENCH_LOCK_PHYSICAL_INPUT=1` never even open SDL/XInput.
pub(super) fn init_source(
    make_host: impl FnOnce() -> Box<dyn Source>,
    make_null: impl FnOnce() -> Box<dyn Source>,
) -> Box<dyn Source> {
    let bench_locked = physical_input_locked();
    let Some(path) = env::var_os("VELO_INPUT_SCRIPT").filter(|item| !item.is_empty()) else {
        SCRIPT_ISOLATION_ACTIVE.store(false, Ordering::Release);
        if bench_locked {
            tracing::info!(
                "VELO_BENCH_LOCK_PHYSICAL_INPUT=1: physical controllers, keys, and mouse locked; exposing synthetic neutral slot 0 only"
            );
            return Box::new(LockedNeutralPad);
        }
        return make_host();
    };
    let path = PathBuf::from(path);
    let contents = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(e) => {
            SCRIPT_ISOLATION_ACTIVE.store(false, Ordering::Release);
            tracing::warn!(path = %path.display(), %e, "input script: not read, none is played");
            return if bench_locked {
                Box::new(LockedNeutralPad)
            } else {
                make_host()
            };
        }
    };
    match parse(&contents) {
        Ok(steps) => {
            let post_compile =
                anchor_post_compile(env::var("VELO_INPUT_SCRIPT_ANCHOR").ok().as_deref());
            let isolated = bench_locked
                || parse_isolation(
                    env::var("VELO_INPUT_SCRIPT_ISOLATE_HOST_PAD")
                        .ok()
                        .as_deref(),
                );
            SCRIPT_ISOLATION_ACTIVE.store(isolated, Ordering::Release);
            let started = (!post_compile).then(process_start);
            let base = if isolated { make_null() } else { make_host() };
            tracing::info!(
                path = %path.display(),
                steps = steps.len(),
                anchor = if post_compile { "post_compile" } else { "process_start" },
                isolated,
                process_age_s = format_args!("{:.1}", started.map_or(0.0, |s| s.elapsed().as_secs_f64())),
                "input script: played on pad slot 0, which is connected from now on"
            );
            Box::new(Scripted {
                host: base,
                isolated,
                started,
                pending: steps,
                buttons: 0,
                releases: Vec::new(),
                sticks: if isolated {
                    [Some((0.0, 0.0)); 2]
                } else {
                    [None; 2]
                },
                triggers: if isolated { [Some(0.0); 2] } else { [None; 2] },
                right_stick_active: false,
            })
        }
        Err((line, e)) => {
            SCRIPT_ISOLATION_ACTIVE.store(false, Ordering::Release);
            tracing::warn!(path = %path.display(), line, "input script: refused, none is played: {e}");
            if bench_locked {
                Box::new(LockedNeutralPad)
            } else {
                make_host()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::KeyState;
    use super::super::Rumbler;
    use super::*;

    struct NoPad;

    impl Source for NoPad {
        fn pad(&mut self, _: usize) -> Option<PadState> {
            None
        }
        fn keys(&mut self) -> Vec<KeyState> {
            Vec::new()
        }
        fn rumbler(&self) -> Rumbler {
            Box::new(|_, _, _| {})
        }
    }

    fn scripted(contents: &str) -> Scripted {
        Scripted {
            host: Box::new(NoPad),
            isolated: false,
            started: Some(Instant::now()),
            pending: parse(contents).unwrap(),
            buttons: 0,
            releases: Vec::new(),
            sticks: [None; 2],
            triggers: [None; 2],
            right_stick_active: false,
        }
    }

    #[test]
    fn a_held_button_outlasts_an_earlier_press_of_it() {
        // `down` holds the button until an `up`: the release a `press` of the
        // same button left pending must not let it go.
        let mut scripted_result = scripted("0s press A 1\n0s down A\n");
        scripted_result.advance();
        std::thread::sleep(Duration::from_millis(20));
        scripted_result.advance();
        assert_eq!(scripted_result.buttons & A, A);

        // A second press holds the button for its own time from when it is made.
        let mut scripted_result = scripted("0s press B 1\n0s press B 10000\n");
        scripted_result.advance();
        std::thread::sleep(Duration::from_millis(20));
        scripted_result.advance();
        assert_eq!(scripted_result.buttons & B, B);
    }

    #[test]
    fn post_compile_anchor_holds_until_gameplay_ready_and_defaults_to_process_start() {
        assert!(!anchor_post_compile(None));
        assert!(!anchor_post_compile(Some("")));
        assert!(!anchor_post_compile(Some("process")));
        assert!(anchor_post_compile(Some("gameplay")));
        assert!(anchor_post_compile(Some(" post_compile ")));
        assert!(anchor_post_compile(Some("GAMEPLAY")));

        let mut scripted = Scripted {
            host: Box::new(NoPad),
            isolated: false,
            started: None,
            pending: parse(
                "0s down A
",
            )
            .unwrap(),
            buttons: 0,
            releases: Vec::new(),
            sticks: [None; 2],
            triggers: [None; 2],
            right_stick_active: false,
        };
        scripted.advance();
        if !velo_gpu::gameplay_ready() {
            assert_eq!(
                scripted.buttons & A,
                0,
                "unanchored post_compile script must wait for gameplay_ready"
            );
            assert!(scripted.started.is_none());
        }
    }

    struct PanicHost;

    impl Source for PanicHost {
        fn pad(&mut self, _: usize) -> Option<PadState> {
            panic!("isolated script must never poll physical host pad");
        }
        fn keys(&mut self) -> Vec<KeyState> {
            panic!("isolated script must never poll host keys");
        }
        fn rumbler(&self) -> Rumbler {
            panic!("isolated script must never access host rumbler");
        }
    }

    #[test]
    fn isolated_script_never_polls_host_and_holds_explicit_neutral_on_zero() {
        assert!(!parse_isolation(None));
        assert!(!parse_isolation(Some("0")));
        assert!(parse_isolation(Some("1")));
        assert!(parse_isolation(Some("true")));

        let mut scripted = Scripted {
            host: Box::new(PanicHost),
            isolated: true,
            started: Some(Instant::now() - Duration::from_secs(10)),
            pending: parse("0s stick r 0.4 0\n1s stick r 0 0\n1s trigger l 0\n").unwrap(),
            buttons: 0,
            releases: Vec::new(),
            sticks: [Some((0.0, 0.0)); 2],
            triggers: [Some(0.0); 2],
            right_stick_active: false,
        };
        let p0 = scripted.pad(0).expect("slot 0 connected");
        assert_eq!((p0.right_x, p0.right_y), (0.0, 0.0));
        assert_eq!(
            scripted.sticks[1],
            Some((0.0, 0.0)),
            "0 0 must hold explicit neutral, not None"
        );
        assert_eq!(scripted.triggers[0], Some(0.0));
        assert!(
            scripted.pad(1).is_none(),
            "slot 1 must be disconnected when isolated"
        );
        assert!(scripted.pad(2).is_none());
        assert!(scripted.keys().is_empty());
        let mut rumbler_result = scripted.rumbler();
        rumbler_result(0, 100, 100);
    }

    #[test]
    fn bench_lock_neutralizes_physical_input_even_without_script() {
        assert!(!parse_bench_lock(None));
        assert!(!parse_bench_lock(Some("0")));
        assert!(!parse_bench_lock(Some("off")));
        assert!(parse_bench_lock(Some("1")));
        assert!(parse_bench_lock(Some("true")));
        assert!(parse_bench_lock(Some(" ON ")));

        let mut locked = LockedNeutralPad;
        let p0 = locked
            .pad(0)
            .expect("synthetic neutral slot 0 must stay connected");
        assert_eq!(p0, PadState::default());
        assert!(locked.pad(1).is_none());
        assert!(locked.pad(2).is_none());
        assert!(locked.pad(3).is_none());
        assert!(locked.keys().is_empty());
        let mut rumbler_result = locked.rumbler();
        rumbler_result(0, u16::MAX, u16::MAX);
    }
}
