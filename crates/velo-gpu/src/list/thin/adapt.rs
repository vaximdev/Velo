//! `VELO_DEFER_LISTS=auto`: whether threads of ours translate the lists
//! written down, chosen by trying both while the title runs.
//!
//! Why: testers' A/Bs of the deferral (larpcity/larp#2837) split by machine.
//! Where cores sit idle (an 18-core Xeon, 12- and 16-core Ryzens under
//! Linux, X3D parts) our threads take the translation off the title's
//! render workers and frames are 12-24% shorter. Where the title already
//! keeps the cores busy (a 5700G, a 5900X under Windows with an RTX 4090),
//! our threads compete with the title's, the submission waits for a list a
//! descheduled thread of ours holds, and frames come long and short in turn.
//! Neither core counts nor cache sizes told the two apart beforehand; the
//! frames themselves do.
//!
//! How: the lists are always written down (`thin`); what changes is who
//! translates a chunk handed over. Deferring, threads of ours do; not, the
//! title's thread that recorded it does, at once, as before the deferral
//! (`Front::hand_over`). The switch takes effect at the next chunk, keeps
//! the chunks of a list in order (a list already with a thread of ours
//! stays with it) and needs no other change to a list.
//!
//! [`Adapt`] tries each way for a [`WINDOW`] in turn, [`PAIRS`] times, then
//! keeps the faster for [`HOLD`] and tries again ([`RETRY`] after a trial
//! that could compare too few pairs). A window is scored by its
//! mean frame time, plus half the mean change from one frame to the next
//! (uneven frames count against a way even when the mean is shorter), plus a
//! quarter of how far its longest frame lies above the mean (a way that
//! hitches loses though its mean is shorter: the window's longest of ~30-60
//! frames is its p97-p98). Only
//! neighbouring windows of a like load are compared (draws a frame within
//! [`LIKE_DRAWS`]), as the title's load moves with the camera. Deferring is
//! kept only if it wins by [`MARGIN`] in most pairs; a tie keeps the title's
//! threads, which costs less processor time.

use std::mem;
use std::time::{Duration, Instant};

/// How long each way is tried at a time.
pub(super) const WINDOW: Duration = Duration::from_millis(1000);
/// What of a window is not counted: lists recorded before the switch are
/// still being submitted.
const SETTLE: Duration = Duration::from_millis(200);
/// Windows of each way per trial.
pub(super) const PAIRS: usize = 6;
/// How long the better way is kept before the next trial.
pub(super) const HOLD: Duration = Duration::from_secs(60);
/// After a trial that could compare too few pairs (menus, a loading screen),
/// how long until the next: not [`HOLD`], which kept the title's threads for
/// the first ~33 s in the world after every start (JokieDev on #3863, -12%).
pub(super) const RETRY: Duration = Duration::from_secs(5);
/// Neighbouring windows are compared only if their draws a frame are within
/// this share of each other.
const LIKE_DRAWS: f64 = 0.20;
/// Below this many draws a frame (menus, loading screens) a window says
/// nothing about the world and is not counted.
const FEW_DRAWS: f64 = 500.0;
/// The share by which deferring must score better in a pair to count as a
/// win.
const MARGIN: f64 = 0.03;
/// The weight of the frame-to-frame change in a window's score.
const UNEVEN: f64 = 0.5;
/// The weight of the longest frame's distance above the mean.
const TAIL: f64 = 0.25;

/// A window's frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Window {
    frames: u32,
    /// Sum of the frame times, ms.
    ms: f64,
    /// Sum of the changes from one frame time to the next, ms.
    steps: f64,
    steps_n: u32,
    draws: f64,
    /// The longest frame, ms.
    worst: f64,
}

impl Window {
    fn add(&mut self, millis: f64, step: Option<f64>, draws: f64) {
        self.frames += 1;
        self.ms += millis;
        self.worst = self.worst.max(millis);
        self.draws += draws;
        if let Some(step) = step {
            self.steps += step;
            self.steps_n += 1;
        }
    }

    fn draws(&self) -> f64 {
        self.draws / f64::from(self.frames.max(1))
    }

    /// Mean frame time, plus [`UNEVEN`] times the mean change from one frame
    /// to the next, plus [`TAIL`] times the longest frame's distance above the
    /// mean, ms; `None` if the window says nothing.
    fn score(&self) -> Option<f64> {
        if self.frames < 3 || self.draws() < FEW_DRAWS {
            return None;
        }
        let mean = self.ms / f64::from(self.frames);
        let uneven = if self.steps_n > 0 {
            self.steps / f64::from(self.steps_n)
        } else {
            0.0
        };
        Some(mean + UNEVEN * uneven + TAIL * (self.worst - mean).max(0.0))
    }
}

/// What a trial found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Verdict {
    pub(super) defer: bool,
    /// Pairs compared, and of them those deferring won.
    pub(super) pairs: usize,
    pub(super) wins: usize,
    /// Median over the pairs of the score with our threads over the score
    /// without (below 1: deferring better).
    pub(super) ratio: f64,
}

/// Decides from pairs of (deferring, not) windows.
pub(super) fn verdict(pairs: &[(Window, Window)]) -> Verdict {
    let mut ratios: Vec<f64> = pairs
        .iter()
        .filter_map(|(enabled, off)| {
            let (left, right) = (enabled.score()?, off.score()?);
            let (da, db) = (enabled.draws(), off.draws());
            ((da - db).abs() <= LIKE_DRAWS * da.max(db)).then_some(left / right)
        })
        .collect();
    let wins = ratios
        .iter()
        .filter(|&&this_ratio| this_ratio < 1.0 - MARGIN)
        .count();
    ratios.sort_by(f64::total_cmp);
    let ratio_count = ratios.len();
    let ratio = if ratio_count == 0 {
        1.0
    } else if ratio_count % 2 == 1 {
        ratios[ratio_count / 2]
    } else {
        (ratios[ratio_count / 2 - 1] + ratios[ratio_count / 2]) / 2.0
    };
    // Most pairs, and at least half the trial's (a trial of few usable
    // pairs keeps the title's threads).
    let defer = ratio_count * 2 >= PAIRS && wins * 2 > ratio_count && ratio < 1.0 - MARGIN;
    Verdict {
        defer,
        pairs: ratio_count,
        wins,
        ratio,
    }
}

#[derive(Debug)]
enum Phase {
    /// Trying: the window under way, deferring or not, and the windows so
    /// far (deferring's waits for its pair).
    Trying {
        since: Instant,
        defer: bool,
        window: Window,
        waiting: Option<Window>,
        pairs: Vec<(Window, Window)>,
    },
    /// Keeping a way until `until`.
    Keeping { until: Instant },
}

/// The controller: told of each presented frame, says which way to
/// translate.
#[derive(Debug)]
pub(super) struct Adapt {
    defer: bool,
    phase: Phase,
    last: Option<Instant>,
    last_ms: Option<f64>,
    drawn: Option<u64>,
}

impl Adapt {
    /// Starts trying at `now`, deferring first.
    pub(super) fn new(current_time: Instant) -> Self {
        Adapt {
            defer: true,
            phase: Phase::Trying {
                since: current_time,
                defer: true,
                window: Window::default(),
                waiting: None,
                pairs: Vec::new(),
            },
            last: None,
            last_ms: None,
            drawn: None,
        }
    }

    /// Whether threads of ours translate now.
    pub(super) fn defer(&self) -> bool {
        self.defer
    }

    /// A frame presented at `now`, with `drawn` draws counted so far. A
    /// verdict when a trial ends.
    pub(super) fn frame(&mut self, current_time: Instant, drawn: u64) -> Option<Verdict> {
        let millis = self.last.map(|this_last| {
            current_time
                .saturating_duration_since(this_last)
                .as_secs_f64()
                * 1000.0
        });
        let draws = self
            .drawn
            .map(|this_drawn| drawn.saturating_sub(this_drawn) as f64);
        let step = match (millis, self.last_ms) {
            (Some(left), Some(right)) => Some((left - right).abs()),
            _ => None,
        };
        self.last = Some(current_time);
        self.last_ms = millis;
        self.drawn = Some(drawn);
        match &mut self.phase {
            Phase::Keeping { until } => {
                if current_time >= *until {
                    self.defer = true;
                    self.phase = Phase::Trying {
                        since: current_time,
                        defer: true,
                        window: Window::default(),
                        waiting: None,
                        pairs: Vec::new(),
                    };
                }
                None
            }
            Phase::Trying {
                since,
                defer,
                window,
                waiting,
                pairs,
            } => {
                let into = current_time.saturating_duration_since(*since);
                if let (Some(millis), Some(draws)) = (millis, draws)
                    && into >= SETTLE
                {
                    window.add(millis, step, draws);
                }
                if into < WINDOW {
                    return None;
                }
                let finished = mem::take(window);
                if *defer {
                    *waiting = Some(finished);
                } else if let Some(enabled) = waiting.take() {
                    pairs.push((enabled, finished));
                }
                *defer = !*defer;
                *since = current_time;
                self.defer = *defer;
                if pairs.len() < PAIRS {
                    return None;
                }
                let verdict_result = verdict(pairs);
                self.defer = verdict_result.defer;
                let following = if verdict_result.pairs * 2 < PAIRS {
                    RETRY
                } else {
                    HOLD
                };
                self.phase = Phase::Keeping {
                    until: current_time + following,
                };
                Some(verdict_result)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames of `ms` each (alternating `ms + jitter` and `ms - jitter`) with
    /// `draws` draws, deferring or not, for `secs` seconds from `at`.
    fn run(
        adapt: &mut Adapt,
        instant: &mut Instant,
        drawn: &mut u64,
        seconds: f64,
        frame: impl Fn(bool, u64) -> (f64, u64),
    ) -> Vec<Verdict> {
        let finish = *instant + Duration::from_secs_f64(seconds);
        let mut output = Vec::new();
        let mut n = 0;
        while *instant < finish {
            let (millis, draws) = frame(adapt.defer(), n);
            n += 1;
            *instant += Duration::from_secs_f64(millis / 1000.0);
            *drawn += draws;
            output.extend(adapt.frame(*instant, *drawn));
        }
        output
    }

    #[test]
    fn deferring_is_kept_where_it_makes_frames_shorter() {
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let run_result = run(&mut adapt, &mut location, &mut drawn, 14.0, |defer, _| {
            (if defer { 25.0 } else { 33.0 }, 6000)
        });
        assert_eq!(run_result.len(), 1, "{run_result:?}");
        assert!(run_result[0].defer, "{run_result:?}");
        assert_eq!(run_result[0].pairs, PAIRS);
        assert!(adapt.defer());
    }

    #[test]
    fn the_titles_threads_are_kept_where_deferring_is_slower() {
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let run_result = run(&mut adapt, &mut location, &mut drawn, 14.0, |defer, _| {
            (if defer { 52.0 } else { 48.0 }, 11_700)
        });
        assert_eq!(run_result.len(), 1, "{run_result:?}");
        assert!(!run_result[0].defer, "{run_result:?}");
        assert!(!adapt.defer());
    }

    #[test]
    fn a_shorter_mean_with_frames_long_and_short_in_turn_loses() {
        // The 5900X + RTX 4090 report: deferring a little shorter on average
        // but each frame 35 ms off the one before.
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let run_result = run(&mut adapt, &mut location, &mut drawn, 16.0, |defer, n| {
            if defer {
                (if n % 2 == 0 { 30.0 } else { 62.0 }, 12_000)
            } else {
                (47.0, 11_800)
            }
        });
        assert!(!run_result[0].defer, "{run_result:?}");
    }

    #[test]
    fn a_shorter_mean_with_a_hitch_every_second_loses() {
        // jfm1894 on #3863: a mean ~19% shorter, but one 80 ms frame in each
        // window; without the tail in the score deferring would win.
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let run_result = run(&mut adapt, &mut location, &mut drawn, 16.0, |defer, n| {
            if defer {
                (if n % 30 == 0 { 80.0 } else { 25.0 }, 6000)
            } else {
                (33.0, 6000)
            }
        });
        assert!(!run_result[0].defer, "{run_result:?}");
    }

    #[test]
    fn a_tie_keeps_the_titles_threads() {
        // At a frame-rate cap both ways give the same frames.
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let run_result = run(&mut adapt, &mut location, &mut drawn, 14.0, |_, _| {
            (16.7, 7000)
        });
        assert!(!run_result[0].defer, "{run_result:?}");
    }

    #[test]
    fn menus_and_loading_screens_decide_nothing() {
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let run_result = run(&mut adapt, &mut location, &mut drawn, 14.0, |defer, _| {
            (if defer { 10.0 } else { 16.0 }, 120)
        });
        assert_eq!(run_result[0].pairs, 0, "{run_result:?}");
        assert!(!run_result[0].defer);
    }

    #[test]
    fn a_trial_in_the_menus_is_retried_soon_not_held() {
        // JokieDev on #3863: the menus' trial (no usable pairs) held the
        // title's threads for HOLD, about 33 s into the world.
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let menus = run(&mut adapt, &mut location, &mut drawn, 14.0, |defer, _| {
            (if defer { 10.0 } else { 16.0 }, 120)
        });
        assert_eq!(menus[0].pairs, 0, "{menus:?}");
        // In the world, well inside HOLD: a real trial has decided already.
        let world = run(&mut adapt, &mut location, &mut drawn, 20.0, |defer, _| {
            (if defer { 25.0 } else { 33.0 }, 6000)
        });
        assert_eq!(world.len(), 1, "{world:?}");
        assert!(world[0].defer && world[0].pairs == PAIRS, "{world:?}");
        assert!(adapt.defer());
    }

    #[test]
    fn windows_of_unlike_load_are_not_compared() {
        let window = Window {
            frames: 40,
            ms: 40.0 * 25.0,
            steps: 0.0,
            steps_n: 39,
            draws: 40.0 * 4000.0,
            worst: 25.0,
        };
        let off = Window {
            frames: 30,
            ms: 30.0 * 33.0,
            steps: 0.0,
            steps_n: 29,
            draws: 30.0 * 9000.0,
            worst: 33.0,
        };
        let verdict_result = verdict(&[(window, off); PAIRS]);
        assert_eq!(verdict_result.pairs, 0);
        assert!(!verdict_result.defer);
    }

    #[test]
    fn the_way_is_kept_for_the_hold_then_tried_again() {
        let (mut location, mut drawn) = (Instant::now(), 0);
        let mut adapt = Adapt::new(location);
        let run_result = run(&mut adapt, &mut location, &mut drawn, 14.0, |defer, _| {
            (if defer { 25.0 } else { 33.0 }, 6000)
        });
        assert_eq!(run_result.len(), 1);
        // Kept: no trial (no switching) until the hold ends.
        let mut switched = false;
        let finish = location + HOLD - Duration::from_secs(1);
        while location < finish {
            location += Duration::from_millis(25);
            drawn += 6000;
            assert!(adapt.frame(location, drawn).is_none());
            switched |= !adapt.defer();
        }
        assert!(!switched);
        // Then tried again, and the second trial ends with a verdict too.
        let run_result = run(&mut adapt, &mut location, &mut drawn, 16.0, |defer, _| {
            (if defer { 40.0 } else { 33.0 }, 6000)
        });
        assert_eq!(run_result.len(), 1, "{run_result:?}");
        assert!(!run_result[0].defer);
    }
}
