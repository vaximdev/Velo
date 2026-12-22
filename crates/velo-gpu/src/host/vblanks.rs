use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;

use crate::pacing::Refresh;

const NS_PER_S: u128 = 1_000_000_000;
const MOST_VBLANKS: u128 = 4;
const TOLERANCE_ONE_IN: u128 = 200;
const HOLD_LEAD_PER_MILLE: u128 = 1;
const MOST_AHEAD: u32 = 1;
const MOST_QUEUED: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Presenting {
    pub vsync: bool,
    pub tearing: bool,
    pub generating: bool,
    pub warping: bool,
    pub cap_pacing: bool,
}

impl Presenting {
    fn engaged(self) -> bool {
        self.vsync && !self.tearing && !self.generating && !self.warping && self.cap_pacing
    }
}

fn per_frame(refresh: Refresh, interval: Duration) -> u32 {
    if refresh.den == 0 || refresh.num <= refresh.den {
        return 1;
    }
    let frame = u128::from(refresh.num) * interval.as_nanos();
    let vblank = u128::from(refresh.den) * NS_PER_S;
    let vblanks = (frame + vblank / 2) / vblank;
    if !(2..=MOST_VBLANKS).contains(&vblanks)
        || frame.abs_diff(vblanks * vblank) * TOLERANCE_ONE_IN > vblanks * vblank
    {
        return 1;
    }
    vblanks as u32
}

pub(super) fn hold_period(refresh: Refresh, vblanks: u32) -> Duration {
    let ns =
        u128::from(vblanks) * u128::from(refresh.den) * NS_PER_S * (1000 - HOLD_LEAD_PER_MILLE)
            / (u128::from(refresh.num.max(1)) * 1000);
    Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
}

pub(super) fn held(
    presenting: Presenting,
    refresh: impl FnOnce() -> Option<Refresh>,
    interval: impl FnOnce() -> Duration,
) -> Option<(u32, Refresh)> {
    if !presenting.engaged() {
        return None;
    }
    let refresh = refresh()?;
    let vblanks = per_frame(refresh, interval());
    (vblanks > 1).then_some((vblanks, refresh))
}

pub(super) fn explicit_held(
    vblanks: u32,
    refresh: impl FnOnce() -> Option<Refresh>,
    interval: impl FnOnce() -> Duration,
) -> Option<(u32, Refresh)> {
    if vblanks < 2 {
        return None;
    }
    let refresh = refresh()?;
    (per_frame(refresh, interval()) == vblanks).then_some((vblanks, refresh))
}

pub(super) fn effective_sync(base: u32, vblanks: u32) -> u32 {
    base.saturating_mul(vblanks).min(MOST_VBLANKS as u32)
}

pub(super) fn drain_flips(
    vblanks: u32,
    mut queued: impl FnMut() -> Option<u32>,
    mut wait_vblank: impl FnMut() -> bool,
) -> u32 {
    let mut waited = 0;
    while vblanks > 1
        && waited < vblanks
        && queued().is_some_and(|flips| (MOST_AHEAD + 1..=MOST_QUEUED).contains(&flips))
        && wait_vblank()
    {
        waited += 1;
    }
    waited
}

pub(super) fn say(vblanks: u32, refresh: Option<Refresh>, interval: Duration) {
    static SAID: AtomicU32 = AtomicU32::new(1);
    if SAID.swap(vblanks, Relaxed) != vblanks {
        tracing::info!(
            sync_interval = vblanks,
            refresh_num = refresh.map_or(0, |r| r.num),
            refresh_den = refresh.map_or(0, |r| r.den),
            frame_interval_us = interval.as_micros() as u64,
            "presents: vsync holds each frame for {vblanks} refreshes"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::generated_present_policy_with_sync;
    use super::super::resolve_present_sync;
    use super::*;
    use std::cell::Cell;
    use std::iter;

    const NTSC_60: Refresh = Refresh {
        num: 60_000,
        den: 1001,
    };

    fn fps(fps: u64) -> Duration {
        Duration::from_micros((1_000_000 + fps / 2) / fps)
    }

    fn on() -> Presenting {
        Presenting {
            vsync: true,
            tearing: false,
            generating: false,
            warping: false,
            cap_pacing: true,
        }
    }

    fn vblanks(presenting: Presenting, refresh: Option<Refresh>, interval: Duration) -> u32 {
        held(presenting, || refresh, || interval).map_or(1, |(k, _)| k)
    }

    #[test]
    fn a_cap_that_divides_the_refresh_is_held_for_that_many_vblanks() {
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(30)), 2);
        assert_eq!(vblanks(on(), Some(NTSC_60), fps(30)), 2);
        assert_eq!(vblanks(on(), Some(Refresh::hz(120)), fps(60)), 2);
        assert_eq!(vblanks(on(), Some(Refresh::hz(120)), fps(40)), 3);
        assert_eq!(vblanks(on(), Some(Refresh::hz(120)), fps(30)), 4);
        assert_eq!(
            vblanks(
                on(),
                Some(Refresh {
                    num: 120_000,
                    den: 1001
                }),
                fps(40)
            ),
            3
        );
    }

    #[test]
    fn a_cap_that_does_not_divide_the_refresh_keeps_one_vblank() {
        assert_eq!(vblanks(on(), Some(Refresh::hz(144)), fps(30)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(45)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(60)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(240)), fps(30)), 1);
        assert_eq!(vblanks(on(), Some(Refresh::hz(165)), fps(40)), 1);
        assert_eq!(
            vblanks(on(), Some(Refresh::hz(60)), Duration::from_micros(34_000)),
            1
        );
        assert_eq!(vblanks(on(), Some(Refresh::hz(60)), fps(1000)), 1);
        assert_eq!(vblanks(on(), None, fps(30)), 1);
        assert_eq!(vblanks(on(), Some(Refresh { num: 60, den: 0 }), fps(30)), 1);
    }

    #[test]
    fn vsync_off_tearing_generation_warp_and_dynamic_pacing_keep_one_vblank_and_never_read_the_display()
     {
        let off = [
            Presenting {
                vsync: false,
                ..on()
            },
            Presenting {
                tearing: true,
                ..on()
            },
            Presenting {
                generating: true,
                ..on()
            },
            Presenting {
                warping: true,
                ..on()
            },
            Presenting {
                cap_pacing: false,
                ..on()
            },
        ];
        for presenting in off {
            let read = held(
                presenting,
                || panic!("display read while {presenting:?}"),
                || panic!("clock read while {presenting:?}"),
            );
            assert_eq!(read, None, "{presenting:?}");
        }
    }

    #[test]
    fn the_hold_leads_the_vblanks_by_a_thousandth() {
        assert_eq!(
            hold_period(Refresh::hz(60), 2),
            Duration::from_nanos(33_300_000)
        );
        assert_eq!(
            hold_period(Refresh::hz(120), 3),
            Duration::from_nanos(24_975_000)
        );
        let ntsc = hold_period(NTSC_60, 2).as_nanos();
        assert!(ntsc < 33_366_667 && ntsc > 33_300_000, "{ntsc}");
    }

    struct Display {
        refresh: Refresh,
    }

    impl Display {
        fn at(&self, vblank: u128) -> u128 {
            (vblank * u128::from(self.refresh.den) * NS_PER_S)
                .div_ceil(u128::from(self.refresh.num))
        }

        fn first_at_or_after(&self, ns: u128) -> u128 {
            (ns * u128::from(self.refresh.num)).div_ceil(u128::from(self.refresh.den) * NS_PER_S)
        }
    }

    const DXGI_DEFAULT_LATENCY: usize = 3;
    const UNDRAINED: Option<u128> = None;
    const PROMPT: Option<u128> = Some(0);
    const LAGGING: Option<u128> = Some(1);
    const STATISTICS: [Option<u128>; 3] = [UNDRAINED, PROMPT, LAGGING];
    const LIGHT_NS: u128 = 9_000_000;
    const HEAVY_NS: u128 = 32_000_000;

    struct Flip {
        vblanks: u128,
        latency_ns: u128,
    }

    fn flips(
        refresh: Refresh,
        clock_ns: u128,
        sync_interval: u128,
        render_ns: u128,
        statistics_lag: Option<u128>,
    ) -> Vec<Flip> {
        const FRAMES: usize = 40_000;
        let display = Display { refresh };
        let vblanks = u32::try_from(sync_interval).expect("a few vblanks");
        let mut last_tick = 0u128;
        let mut free = 0u128;
        let mut displayed: Vec<u128> = Vec::with_capacity(FRAMES);
        let mut output = Vec::with_capacity(FRAMES);
        for _ in 0..FRAMES {
            let due = (free / clock_ns + 1).max(last_tick + 1);
            let begin = if due > last_tick + 1 {
                last_tick = due - 1;
                free
            } else {
                last_tick = due;
                due * clock_ns
            };
            let presented = begin + render_ns;
            let earliest = display.first_at_or_after(presented + 1);
            let vblank = displayed
                .last()
                .map_or(earliest, |&value| earliest.max(value + sync_interval));
            if let Some(&s) = displayed.last() {
                output.push(Flip {
                    vblanks: vblank - s,
                    latency_ns: display.at(vblank) - begin,
                });
            }
            displayed.push(vblank);
            let current_time = Cell::new(presented);
            if let Some(lag) = statistics_lag {
                drain_flips(
                    vblanks,
                    || {
                        u32::try_from(
                            displayed
                                .iter()
                                .rev()
                                .take_while(|&&this_displayed| {
                                    display.at(this_displayed + lag) > current_time.get()
                                })
                                .count(),
                        )
                        .ok()
                    },
                    || {
                        current_time
                            .set(display.at(display.first_at_or_after(current_time.get() + 1)));
                        true
                    },
                );
            }
            free = displayed
                .len()
                .checked_sub(DXGI_DEFAULT_LATENCY + 1)
                .map_or(current_time.get(), |value| {
                    current_time.get().max(display.at(displayed[value]))
                });
        }
        output
    }

    fn shown_vblanks(
        refresh: Refresh,
        clock_ns: u128,
        sync_interval: u128,
        render_ns: u128,
        statistics_lag: Option<u128>,
    ) -> Vec<u128> {
        flips(refresh, clock_ns, sync_interval, render_ns, statistics_lag)
            .iter()
            .map(|item| item.vblanks)
            .collect()
    }

    fn clock_held(refresh: Refresh, limit: Duration) -> (u128, u128) {
        let (k, refresh) =
            held(on(), || Some(refresh), || limit).expect("the cap divides the refresh");
        (limit.min(hold_period(refresh, k)).as_nanos(), u128::from(k))
    }

    #[test]
    fn a_held_cap_shows_every_frame_for_exactly_its_vblanks_whichever_clock_runs_faster() {
        let ppm = |hz: u32, shift: i64| Refresh {
            num: (i64::from(hz) * 1_000_000 + i64::from(hz) * shift) as u32,
            den: 1_000_000,
        };
        for statistics in STATISTICS {
            for refresh in [
                Refresh::hz(60),
                NTSC_60,
                ppm(60, 17),
                ppm(60, -17),
                ppm(60, 300),
                ppm(60, -300),
            ] {
                for render in [LIGHT_NS, HEAVY_NS] {
                    let (clock, k) = clock_held(refresh, fps(30));
                    let displayed = shown_vblanks(refresh, clock, k, render, statistics);
                    let off: Vec<_> = displayed
                        .iter()
                        .enumerate()
                        .skip(8)
                        .filter(|&(_, &item)| item != k)
                        .take(4)
                        .collect();
                    assert!(
                        off.is_empty(),
                        "{refresh:?} clock={clock} k={k} render={render} statistics={statistics:?}: {off:?}"
                    );
                }
            }
            for (refresh, limit) in [
                (Refresh::hz(120), fps(40)),
                (Refresh::hz(120), fps(30)),
                (ppm(120, 50), fps(60)),
            ] {
                let (clock, k) = clock_held(refresh, limit);
                let displayed = shown_vblanks(refresh, clock, k, LIGHT_NS, statistics);
                assert!(
                    displayed
                        .iter()
                        .skip(8)
                        .all(|&this_displayed| this_displayed == k),
                    "{refresh:?} cap={limit:?} statistics={statistics:?}"
                );
            }
        }
    }

    #[test]
    fn an_unheld_cap_slower_than_the_vblanks_slips_a_frame() {
        let fast_display = Refresh {
            num: 60_018_000,
            den: 1_000_000,
        };
        let (_, k) = clock_held(fast_display, fps(30));
        let displayed = shown_vblanks(fast_display, fps(30).as_nanos(), k, LIGHT_NS, PROMPT);
        assert!(
            displayed
                .iter()
                .skip(8)
                .any(|&this_displayed| this_displayed > k)
        );
    }

    #[test]
    fn draining_keeps_a_held_frame_within_two_holds_of_its_start_where_the_default_queue_piles_up()
    {
        for refresh in [Refresh::hz(60), NTSC_60] {
            let (clock, k) = clock_held(refresh, fps(30));
            let held_ns = Display { refresh }.at(k);
            for render in [LIGHT_NS, HEAVY_NS] {
                let latest = |statistics| {
                    flips(refresh, clock, k, render, statistics)
                        .iter()
                        .skip(30_000)
                        .map(|item| item.latency_ns)
                        .max()
                        .expect("frames were shown")
                };
                for statistics in [PROMPT, LAGGING] {
                    let drained = latest(statistics);
                    assert!(
                        drained <= 2 * held_ns + 1,
                        "{refresh:?} render={render} {statistics:?}: drained {drained} ns"
                    );
                }
                let piled = latest(UNDRAINED);
                assert!(
                    piled >= 3 * held_ns,
                    "{refresh:?} render={render}: the default queue only reached {piled} ns"
                );
            }
        }
    }

    fn drained(vblanks: u32, counts: &[Option<u32>]) -> u32 {
        let mut counts = counts.iter().copied().chain(iter::repeat(Some(2)));
        drain_flips(vblanks, || counts.next().flatten(), || true)
    }

    #[test]
    fn draining_waits_a_vblank_at_a_time_while_an_older_present_is_unshown_and_never_past_its_hold()
    {
        assert_eq!(drained(2, &[Some(2), Some(2), Some(1)]), 2);
        assert_eq!(drained(4, &[Some(3), Some(2), Some(1)]), 2);
        assert_eq!(drained(2, &[Some(1)]), 0);
        assert_eq!(drained(2, &[Some(0)]), 0);
        assert_eq!(drained(2, &[]), 2);
        assert_eq!(drained(3, &[]), 3);
        assert_eq!(drained(2, &[None]), 0);
        assert_eq!(drained(2, &[Some(MOST_QUEUED + 1)]), 0);
        assert_eq!(drained(2, &[Some(u32::MAX)]), 0);
        assert_eq!(drain_flips(2, || Some(2), || false), 0);
        assert_eq!(
            drain_flips(
                1,
                || panic!("statistics read for one vblank"),
                || panic!("waited for one vblank")
            ),
            0
        );
    }

    #[test]
    fn the_present_interval_is_the_policys_times_the_held_vblanks() {
        assert_eq!(effective_sync(1, 2), 2);
        assert_eq!(effective_sync(1, 4), 4);
        assert_eq!(effective_sync(1, 1), 1);
        assert_eq!(effective_sync(0, 2), 0);
    }

    #[test]
    fn a_generator_presenting_the_frame_releases_the_vblank_hold() {
        let _guard = crate::frame::tests::TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let hold = crate::frame::paced_interval() * 999 / 1000;
        crate::frame::hold_to_vblanks(Some(hold));
        let retained = crate::frame::clock_interval();
        let vblanks =
            super::super::present_vblanks(windows::Win32::Foundation::HWND::default(), true, None);
        let released = crate::frame::clock_interval();
        crate::frame::hold_to_vblanks(None);
        assert_eq!(
            (retained, vblanks, released),
            (hold, 1, crate::frame::paced_interval())
        );
    }

    fn explicit_two(refresh: Refresh, interval: Duration) -> (Option<Duration>, u32) {
        let retained = explicit_held(2, || Some(refresh), || interval);
        let (sync, flag_bits) =
            generated_present_policy_with_sync(true, true, false, false, Some(2));
        let (sync, _, _) =
            resolve_present_sync(sync, flag_bits, retained.map_or(1, |(k, _)| k), Some(2));
        (retained.map(|(k, refresh)| hold_period(refresh, k)), sync)
    }

    #[test]
    fn an_explicit_sync_interval_holds_only_a_frame_that_spans_exactly_that_many_vblanks() {
        let thirty = Duration::from_nanos(33_333_333);
        assert_eq!(explicit_two(Refresh::hz(240), thirty), (None, 2));
        assert_eq!(
            explicit_two(Refresh::hz(240), Duration::from_nanos(8_333_333)),
            (Some(Duration::from_nanos(8_325_000)), 2)
        );
        assert_eq!(
            explicit_two(Refresh::hz(60), thirty),
            (Some(Duration::from_nanos(33_300_000)), 2)
        );
        assert_eq!(
            explicit_two(Refresh::hz(240), Duration::from_millis(1)),
            (None, 2)
        );
        assert_eq!(
            explicit_held(
                1,
                || panic!("display read for one vblank"),
                || panic!("clock read")
            ),
            None
        );
    }
}
