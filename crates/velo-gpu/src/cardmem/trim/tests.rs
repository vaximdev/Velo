use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::rules::{
    self, Candidate, EASE_S, GAP, KEPT_FLOOR_MS, Kind, Load, OVER_KEPT_FLOOR_MS,
    OVER_PROTECT_FRAMES, OVER_PROTECT_MS, PROTECT_FRAMES, PROTECT_MS, STRETCH_MOST, TICK_MS, Tier,
    WINDOW_S,
};
use super::{Gone, Sources, State, made_again_at, parse_trim_enabled, step};
use crate::cardmem::commit::{self, is_oom_hresult, parse_give_back_enabled, retry_once_with};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

fn moment(frames: u64, tenths: u64) -> u64 {
    (frames << 32) | (tenths & 0xffff_ffff)
}

#[derive(Default)]
struct FakeSources {
    now: u64,
    offer_calls: u64,
    release_heap_calls: u64,
    last_release_tier: Option<Tier>,
    candidates: Vec<Candidate>,
    /// Optional keys whose `used` timestamp mutates between `offer` and `let_go` (TOCTOU).
    touch_before_let_go: Vec<[u64; 2]>,
    evicted: Vec<Candidate>,
    /// Simulated live table of `(key -> current_used)` for TOCTOU verification.
    live_used: HashMap<[u64; 2], u64>,
}

impl FakeSources {
    fn with_candidates(current_time: u64, candidates: Vec<Candidate>) -> Self {
        let mut live_used = HashMap::new();
        for option in &candidates {
            live_used.insert(option.key, option.used);
        }
        Self {
            now: current_time,
            candidates,
            live_used,
            ..Self::default()
        }
    }
}

impl Sources for FakeSources {
    fn now(&self) -> u64 {
        self.now
    }

    fn offer(&mut self, millis: u64, frames: u64, output: &mut Vec<Candidate>) {
        self.offer_calls += 1;
        for option in &self.candidates {
            let current_used = self
                .live_used
                .get(&option.key)
                .copied()
                .unwrap_or(option.used);
            if rules::idle(self.now, current_used, millis, frames) {
                output.push(Candidate {
                    used: current_used,
                    ..*option
                });
            }
        }
        // Simulate a concurrent touch happening right between `offer()` and `let_go()`.
        for lookup_key in &self.touch_before_let_go {
            self.live_used.insert(*lookup_key, self.now);
        }
    }

    fn let_go(&mut self, category: Kind, chosen: &[Candidate]) -> Gone {
        let mut missing = Gone::none();
        for item in chosen {
            assert_eq!(item.kind, category);
            // Re-verify TOCTOU `used == c.used` and `!c.held` as real sources do.
            if item.held {
                continue;
            }
            if self.live_used.get(&item.key).copied() != Some(item.used) {
                continue;
            }
            self.live_used.remove(&item.key);
            self.candidates.retain(|option| option.key != item.key);
            self.evicted.push(*item);
            missing.push(item.bytes, item.key);
        }
        missing
    }

    fn release_empty_heaps(&mut self, tier: Tier, _freed_bytes: u64) -> u64 {
        self.release_heap_calls += 1;
        self.last_release_tier = Some(tier);
        0
    }
}

// =========================================================================
// Tier A.1: 5-tier pressure curve, hysteresis, Calm zero-work, byte goal
// =========================================================================

#[test]
fn calm_below_target_has_zero_goal_and_zero_eviction_work() {
    // RTX 5090 steady-state: 10 GiB used of 29 GiB OS budget (~34%), plus 16 GB card at 60%.
    for (allowance, consumed) in [
        (29 * GIB, 10 * GIB),
        (29 * GIB, 11 * GIB),
        (16 * GIB, 9 * GIB),
        (10 * GIB, 6 * GIB),
    ] {
        let load = Load {
            used: consumed,
            kept: 512 * MIB,
            budget: allowance,
        };
        assert_eq!(rules::tier(&load, Tier::Calm), Tier::Calm);
        assert_eq!(
            rules::goal(&load, Tier::Calm),
            0,
            "Calm below target must have goal == 0"
        );

        let mut current_state = State::new();
        let current_time = moment(50_000, 100_000);
        let cold = Candidate {
            kind: Kind::Texture,
            key: [1, 0],
            used: moment(1, 1),
            bytes: 64 * MIB,
            held: false,
            back: false,
        };
        let mut sources = FakeSources::with_candidates(current_time, vec![cold]);
        for _ in 0..16 {
            let tick = step(&mut current_state, Some(load), &mut sources, true, 0);
            assert_eq!(current_state.tier(), Tier::Calm);
            assert_eq!(tick.tier, Some(Tier::Calm));
            assert!(
                !tick.passed,
                "Calm below target must never execute an eviction pass"
            );
            assert_eq!(tick.goal, 0);
            assert_eq!(tick.total_objects(), 0);
        }
        assert_eq!(
            sources.offer_calls, 0,
            "Calm below target must incur zero candidate scans"
        );
        assert_eq!(sources.release_heap_calls, 0);
    }
}

#[test]
fn five_tier_age_curve_and_downward_hysteresis() {
    assert_eq!(Tier::Calm.pass().idle_ms, 300_000);
    assert_eq!(Tier::Steady.pass().idle_ms, 60_000);
    assert_eq!(Tier::Warm.pass().idle_ms, 20_000);
    assert_eq!(Tier::Critical.pass().idle_ms, 5_000);
    assert_eq!(Tier::Over.pass().idle_ms, 2_000);

    let allowance = 10 * GIB;
    let load_pct = |pct: u64| Load {
        used: ((u128::from(allowance) * u128::from(pct)).div_ceil(100)) as u64,
        kept: 0,
        budget: allowance,
    };

    // Upward transitions at exact thresholds 70 / 80 / 88 / 100%.
    assert_eq!(rules::tier(&load_pct(69), Tier::Calm), Tier::Calm);
    assert_eq!(rules::tier(&load_pct(70), Tier::Calm), Tier::Steady);
    assert_eq!(rules::tier(&load_pct(79), Tier::Steady), Tier::Steady);
    assert_eq!(rules::tier(&load_pct(80), Tier::Steady), Tier::Warm);
    assert_eq!(rules::tier(&load_pct(87), Tier::Warm), Tier::Warm);
    assert_eq!(rules::tier(&load_pct(88), Tier::Warm), Tier::Critical);
    assert_eq!(rules::tier(&load_pct(99), Tier::Critical), Tier::Critical);
    assert_eq!(rules::tier(&load_pct(100), Tier::Critical), Tier::Over);
    // Sudden upward jump from Calm straight to Critical / Over.
    assert_eq!(rules::tier(&load_pct(90), Tier::Calm), Tier::Critical);
    assert_eq!(rules::tier(&load_pct(102), Tier::Calm), Tier::Over);

    // Downward hysteresis (GAP = 4%): Over stays Over while used > target (93.75% for 10 GiB).
    let target = load_pct(100).target();
    assert_eq!(
        rules::tier(
            &Load {
                used: target + 1,
                kept: 0,
                budget: allowance
            },
            Tier::Over
        ),
        Tier::Over
    );
    assert_eq!(
        rules::tier(
            &Load {
                used: target,
                kept: 0,
                budget: allowance
            },
            Tier::Over
        ),
        Tier::Critical
    );

    // Critical (88%) holds down through 88 - GAP = 84%, drops at 83%.
    assert_eq!(
        rules::tier(&load_pct(88 - GAP), Tier::Critical),
        Tier::Critical
    );
    assert_eq!(
        rules::tier(&load_pct(88 - GAP - 1), Tier::Critical),
        Tier::Warm
    );

    // Warm (80%) holds down through 76%, drops at 75%.
    assert_eq!(rules::tier(&load_pct(80 - GAP), Tier::Warm), Tier::Warm);
    assert_eq!(
        rules::tier(&load_pct(80 - GAP - 1), Tier::Warm),
        Tier::Steady
    );

    // Steady (70%) holds down through 66%, drops at 65%.
    assert_eq!(rules::tier(&load_pct(70 - GAP), Tier::Steady), Tier::Steady);
    assert_eq!(
        rules::tier(&load_pct(70 - GAP - 1), Tier::Steady),
        Tier::Calm
    );
}

#[test]
fn byte_goal_stops_eviction_without_dumping_working_set() {
    // 10 GiB budget at 85.25% while held in Critical (target line = 84%): goal ~= 128 MiB.
    let allowance = 10 * GIB;
    let target_84 = (u128::from(allowance) * 84 / 100) as u64;
    let load = Load {
        used: target_84 + 128 * MIB,
        kept: 0,
        budget: allowance,
    };
    let goal_result = rules::goal(&load, Tier::Critical);
    assert_eq!(goal_result, 128 * MIB);

    // Offer 2 GiB (32 x 64 MiB) of cold candidates, oldest first.
    let current_time = moment(10_000, 10_000);
    let offered: Vec<Candidate> = (0..32u64)
        .map(|index| Candidate {
            kind: Kind::Texture,
            key: [index + 1, 0],
            used: moment(100 + index, 100 + index),
            bytes: 64 * MIB,
            held: false,
            back: false,
        })
        .collect();
    let chosen = rules::choose(&offered, current_time, Tier::Critical, 1, goal_result);
    let total: u64 = chosen.iter().map(|this_chosen| this_chosen.bytes).sum();
    assert_eq!(
        chosen.len(),
        2,
        "must stop right at 128 MiB goal instead of dumping 2 GiB"
    );
    assert_eq!(total, 128 * MIB);
    assert_eq!(chosen[0].key[0], 1, "oldest candidate first");
    assert_eq!(chosen[1].key[0], 2, "second oldest candidate second");
}

// =========================================================================
// Tier A.2: Thrash-backoff `stretch` & `Tier::Over` bypass
// =========================================================================

#[test]
fn made_again_soon_doubles_stretch_and_quiet_seconds_decay_to_1x() {
    let mut current_state = State::new();
    let ticks_per_sec = 1000 / TICK_MS;
    let allowance = 10 * GIB;
    let warm = Load {
        used: 82 * allowance / 100,
        kept: 0,
        budget: allowance,
    };
    let current_time = moment(20_000, 20_000);
    let mut sources = FakeSources::with_candidates(current_time, Vec::new());

    assert_eq!(current_state.stretch(), 1);
    // Feed 4 back_soon events in 1 second -> stretch doubles 1x -> 2x.
    for index in 0..ticks_per_sec {
        step(
            &mut current_state,
            Some(warm),
            &mut sources,
            false,
            if index == 0 { 4 } else { 0 },
        );
    }
    assert_eq!(current_state.stretch(), 2);

    // Feed another burst -> doubles 2x -> 4x (STRETCH_MOST cap).
    for index in 0..ticks_per_sec {
        step(
            &mut current_state,
            Some(warm),
            &mut sources,
            false,
            if index == 0 { 4 } else { 0 },
        );
    }
    assert_eq!(current_state.stretch(), STRETCH_MOST);

    // Further bursts stay clamped at STRETCH_MOST.
    for index in 0..ticks_per_sec {
        step(
            &mut current_state,
            Some(warm),
            &mut sources,
            false,
            if index == 0 { 8 } else { 0 },
        );
    }
    assert_eq!(current_state.stretch(), STRETCH_MOST);

    // Verify `choose` multiplies Warm idle age (20s / 600f) by stretch (4x = 80s / 2400f).
    let cand_50s = Candidate {
        kind: Kind::Texture,
        key: [99, 0],
        used: moment(20_000 - 1_500, 20_000 - 500), // 50s, 1500f old
        bytes: 32 * MIB,
        held: false,
        back: false,
    };
    assert!(
        rules::choose(
            &[cand_50s],
            current_time,
            Tier::Warm,
            current_state.stretch(),
            64 * MIB
        )
        .is_empty(),
        "50s candidate must be spared when Warm 20s is stretched 4x to 80s"
    );
    // Independently verify BOTH time-stretch (ms * stretch) and frame-stretch (frames * stretch).
    let cand_millis_bound = Candidate {
        used: moment(20_000 - 3_000, 20_000 - 500), // 3000f >= 2400f, but 50s < 80s
        ..cand_50s
    };
    assert!(
        rules::choose(
            &[cand_millis_bound],
            current_time,
            Tier::Warm,
            current_state.stretch(),
            64 * MIB
        )
        .is_empty(),
        "ms-bound candidate must be spared by idle_ms * stretch even when frame age passes"
    );
    let cand_frames_bound = Candidate {
        used: moment(20_000 - 1_500, 20_000 - 900), // 90s >= 80s, but 1500f < 2400f
        ..cand_50s
    };
    assert!(
        rules::choose(
            &[cand_frames_bound],
            current_time,
            Tier::Warm,
            current_state.stretch(),
            64 * MIB
        )
        .is_empty(),
        "frame-bound candidate must be spared by idle_frames * stretch even when ms age passes"
    );
    let cand_90s = Candidate {
        used: moment(20_000 - 2_700, 20_000 - 900), // 90s, 2700f old
        ..cand_50s
    };
    assert_eq!(
        rules::choose(
            &[cand_90s],
            current_time,
            Tier::Warm,
            current_state.stretch(),
            64 * MIB
        )
        .len(),
        1,
        "90s candidate exceeds stretched 80s age and is evicted"
    );

    // Let window drain + EASE_S quiet seconds -> decays 4x -> 2x.
    for _ in 0..((WINDOW_S as u64 + EASE_S) * ticks_per_sec) {
        step(&mut current_state, Some(warm), &mut sources, false, 0);
    }
    assert_eq!(current_state.stretch(), 2, "quiet period decays 4x -> 2x");

    // Another EASE_S quiet seconds -> decays 2x -> 1x.
    for _ in 0..(EASE_S * ticks_per_sec) {
        step(&mut current_state, Some(warm), &mut sources, false, 0);
    }
    assert_eq!(
        current_state.stretch(),
        1,
        "second quiet period decays 2x -> 1x"
    );
}

#[test]
fn tier_over_bypasses_stretch_and_back_protection() {
    let current_time = moment(5_000, 5_000);
    // 3 s / 90 frames old, previously remade (`back = true`), kept mip (`Kind::Mips` < 10s floor).
    let recent_back_texture = Candidate {
        kind: Kind::Texture,
        key: [1, 0],
        used: moment(5_000 - 90, 5_000 - 30),
        bytes: 32 * MIB,
        held: false,
        back: true,
    };
    let recent_mip = Candidate {
        kind: Kind::Mips,
        key: [2, 0],
        used: moment(5_000 - 90, 5_000 - 30),
        bytes: 16 * MIB,
        held: false,
        back: false,
    };

    // At Critical (5s) with stretch 4x: neither is eligible (and back/KEPT_FLOOR also protect).
    assert!(
        rules::choose(
            &[recent_back_texture, recent_mip],
            current_time,
            Tier::Critical,
            STRETCH_MOST,
            128 * MIB
        )
        .is_empty()
    );

    // Even a 30s-old `back = true` texture is protected below Over (`PROTECT_MS = 60s`).
    let back_30s = Candidate {
        used: moment(5_000 - 900, 5_000 - 300),
        ..recent_back_texture
    };
    assert!(PROTECT_MS == 60_000 && PROTECT_FRAMES == 1_800 && KEPT_FLOOR_MS == 10_000);
    assert!(rules::choose(&[back_30s], current_time, Tier::Critical, 1, 128 * MIB).is_empty());

    // At Tier::Over: recently thrashing (`back = true`, 3 s) and fresh kept mip (3 s) stay protected
    // (15 s / 450 f and 5 s floors) and respect stretch backoff, preventing 2 s grainy-road thrash loops.
    assert!(
        rules::choose(
            &[recent_back_texture, recent_mip],
            current_time,
            Tier::Over,
            STRETCH_MOST,
            128 * MIB
        )
        .is_empty(),
        "Tier::Over must not re-evict freshly thrashed textures or <5 s kept mips every 2 s"
    );
    assert!(
        rules::choose(
            &[recent_back_texture, recent_mip],
            current_time,
            Tier::Over,
            1,
            128 * MIB
        )
        .is_empty(),
        "Tier::Over must still honor OVER_PROTECT_MS and OVER_KEPT_FLOOR_MS floors"
    );

    // Genuinely idle objects ARE still reclaimed at Tier::Over:
    // - non-thrashing 3 s texture at stretch=1
    // - kept mip past OVER_KEPT_FLOOR_MS (6 s) at stretch=1
    // - previously-evicted texture past OVER_PROTECT_MS / OVER_PROTECT_FRAMES (20 s / 600 f) at stretch=1
    let idle_texture_3s = Candidate {
        back: false,
        ..recent_back_texture
    };
    let stale_mip_6s = Candidate {
        used: moment(5_000 - 180, 5_000 - 60),
        ..recent_mip
    };
    let stale_back_20s = Candidate {
        used: moment(5_000 - 600, 5_000 - 200),
        ..recent_back_texture
    };
    assert_eq!(OVER_PROTECT_MS, 15_000);
    assert_eq!(OVER_PROTECT_FRAMES, 450);
    assert_eq!(OVER_KEPT_FLOOR_MS, 5_000);
    let over_chosen = rules::choose(
        &[idle_texture_3s, stale_mip_6s, stale_back_20s],
        current_time,
        Tier::Over,
        1,
        128 * MIB,
    );
    assert_eq!(
        over_chosen.len(),
        3,
        "Tier::Over must still reclaim genuinely idle over-budget memory"
    );
    // Under max thrash backoff (stretch=4x -> 8 s / 240 f), 3 s / 6 s items wait while 20 s item still yields.
    let backed_off = rules::choose(
        &[idle_texture_3s, stale_mip_6s, stale_back_20s],
        current_time,
        Tier::Over,
        STRETCH_MOST,
        128 * MIB,
    );
    assert_eq!(backed_off.len(), 1);
    assert_eq!(backed_off[0].key, stale_back_20s.key);
}

#[test]
fn noop_empty_heap_sweep_backs_off_exponentially_and_resets_on_progress() {
    let mut current_state = State::new();
    let allowance = 10 * GIB;
    let over = Load {
        used: allowance + 64 * MIB,
        kept: 0,
        budget: allowance,
    };
    let current_time = moment(10_000, 10_000);
    let mut sources = FakeSources::with_candidates(current_time, Vec::new());

    // First escalation tick into Over runs release_empty_heaps once (no-op -> cooldown 8 ticks).
    let _ = step(&mut current_state, Some(over), &mut sources, false, 0);
    assert_eq!(sources.release_heap_calls, 1);

    // Next 7 ticks (1.75 s) at Over with freed_bytes == 0 must NOT hammer release_empty_heaps.
    for _ in 0..7 {
        let _ = step(&mut current_state, Some(over), &mut sources, false, 0);
    }
    assert_eq!(
        sources.release_heap_calls, 1,
        "no-op empty-heap sweeps must back off instead of firing every 250 ms"
    );

    // Tick 9 (after 8-tick backoff) retries once -> still no-op -> backs off to 16 ticks.
    let _ = step(&mut current_state, Some(over), &mut sources, false, 0);
    assert_eq!(sources.release_heap_calls, 2);
    for _ in 0..15 {
        let _ = step(&mut current_state, Some(over), &mut sources, false, 0);
    }
    assert_eq!(
        sources.release_heap_calls, 2,
        "second no-op must double cooldown to 16 ticks"
    );

    // Actually evicting an object (freed_bytes > 0) resets cooldown and runs release_empty_heaps immediately.
    let evictable = Candidate {
        kind: Kind::Texture,
        key: [99, 0],
        used: moment(1_000, 1_000),
        bytes: 32 * MIB,
        held: false,
        back: false,
    };
    sources.candidates.push(evictable);
    sources.live_used.insert(evictable.key, evictable.used);
    let tick = step(&mut current_state, Some(over), &mut sources, false, 0);
    assert_eq!(tick.total_bytes(), 32 * MIB);
    assert_eq!(
        sources.release_heap_calls, 3,
        "real eviction must trigger empty-heap release immediately"
    );
}

// =========================================================================
// Tier A.3: TOCTOU & held protection
// =========================================================================

#[test]
fn toctou_touch_between_offer_and_let_go_aborts_eviction_and_held_is_spared() {
    let current_time = moment(10_000, 10_000);
    let previous = moment(1_000, 1_000);
    let touched = Candidate {
        kind: Kind::Texture,
        key: [10, 0],
        used: previous,
        bytes: 32 * MIB,
        held: false,
        back: false,
    };
    let retained = Candidate {
        kind: Kind::Shadow,
        key: [20, 0],
        used: previous,
        bytes: 32 * MIB,
        held: true,
        back: false,
    };
    let cold_ok = Candidate {
        kind: Kind::Texture,
        key: [30, 0],
        used: previous,
        bytes: 32 * MIB,
        held: false,
        back: false,
    };

    let mut sources = FakeSources::with_candidates(current_time, vec![touched, retained, cold_ok]);
    sources.touch_before_let_go.push(touched.key);

    let mut current_state = State::new();
    let allowance = 8 * GIB;
    let load = Load {
        used: 90 * allowance / 100,
        kept: 0,
        budget: allowance,
    };
    let tick = step(&mut current_state, Some(load), &mut sources, true, 0);
    assert!(tick.passed);
    assert_eq!(
        tick.total_objects(),
        1,
        "only untouched unheld candidate should be evicted"
    );
    assert_eq!(sources.evicted.len(), 1);
    assert_eq!(sources.evicted[0].key, cold_ok.key);
    assert!(
        sources.live_used.contains_key(&touched.key),
        "TOCTOU-touched object must remain live"
    );
    assert!(
        sources.live_used.contains_key(&retained.key),
        "held object must remain live"
    );
    assert!(sources.release_heap_calls >= 1);
    assert_eq!(sources.last_release_tier, Some(Tier::Critical));
}

// =========================================================================
// Tier A.4: Targeted descriptor coherence (zero global SEQ bump) + made_again
// =========================================================================

#[test]
fn texture_trimmed_invalidates_targeted_range_without_bumping_global_seq() {
    use crate::descriptor::stage;

    let address = 0x0000_7777_0040_0000u64;
    let _rec = stage::test_placed_record(address);
    let sequence_before = stage::seq();
    let bseq_before = stage::buffer_seq();

    stage::texture_trimmed(address, address + 1);

    assert_eq!(
        stage::seq(),
        sequence_before,
        "targeted texture_trimmed must NEVER bump global stage::SEQ (prevents ADS hitch)"
    );
    assert_eq!(
        stage::buffer_seq(),
        bseq_before,
        "targeted texture_trimmed must NEVER bump stage::BUFFER_SEQ"
    );

    // Also verify made_again_at counts both total remakes and within-30s back_soon.
    let earlier = super::stats();
    let t_trim = moment(500, 1_000);
    made_again_at(Kind::Texture, t_trim, moment(510, 1_050)); // 5s later -> soon!
    made_again_at(Kind::Texture, t_trim, moment(2_000, 1_500)); // 50s later -> not soon
    let later = super::stats();
    assert_eq!(
        later.made_again[Kind::Texture as usize],
        earlier.made_again[Kind::Texture as usize] + 2
    );
    assert_eq!(
        later.back_soon[Kind::Texture as usize],
        earlier.back_soon[Kind::Texture as usize] + 1
    );
}

// =========================================================================
// Tier A.5 & A.6: Commit-refusal single retry, OOM filter, re-entrancy, switches
// =========================================================================

#[test]
fn commit_retry_recovers_once_caps_at_one_retry_and_honors_disable_switch() {
    use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY, S_OK};
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};

    assert!(is_oom_hresult(E_OUTOFMEMORY));
    assert!(is_oom_hresult(windows::core::HRESULT(
        0x8007_05AF_u32 as i32
    ))); // ERROR_COMMITMENT_LIMIT
    assert!(is_oom_hresult(windows::core::HRESULT(
        0x8007_0008_u32 as i32
    ))); // ERROR_NOT_ENOUGH_MEMORY
    assert!(!is_oom_hresult(DXGI_ERROR_DEVICE_REMOVED));
    assert!(!is_oom_hresult(DXGI_ERROR_DEVICE_RESET));
    assert!(!is_oom_hresult(E_INVALIDARG));
    assert!(!is_oom_hresult(S_OK));

    // 1. First refusal -> reclaim runs once -> single retry succeeds.
    let earlier = commit::stats();
    let (mut attempts, mut reclaims) = (0u32, 0u32);
    let resource: Result<u32, windows::core::HRESULT> = retry_once_with(
        true,
        "test-alloc",
        64 * MIB,
        |status_code| is_oom_hresult(*status_code),
        || {
            reclaims += 1;
            128 * MIB
        },
        || {
            attempts += 1;
            if attempts == 1 {
                Err(E_OUTOFMEMORY)
            } else {
                Ok(42)
            }
        },
    );
    assert_eq!(resource, Ok(42));
    assert_eq!((attempts, reclaims), (2, 1));
    let mid = commit::stats();
    assert_eq!(mid.refused, earlier.refused + 1);
    assert_eq!(mid.recovered, earlier.recovered + 1);
    assert_eq!(mid.refused_again, earlier.refused_again);
    assert!(mid.reclaimed_bytes >= earlier.reclaimed_bytes + 128 * MIB);

    // 2. Double refusal -> strictly 1 retry max (2 attempts total), zero loop.
    let (mut attempts2, mut reclaims2) = (0u32, 0u32);
    let res2: Result<u32, windows::core::HRESULT> = retry_once_with(
        true,
        "test-double-oom",
        64 * MIB,
        |status_code| is_oom_hresult(*status_code),
        || {
            reclaims2 += 1;
            16 * MIB
        },
        || {
            attempts2 += 1;
            Err(E_OUTOFMEMORY)
        },
    );
    assert_eq!(res2, Err(E_OUTOFMEMORY));
    assert_eq!((attempts2, reclaims2), (2, 1));
    let after2 = commit::stats();
    assert_eq!(after2.refused_again, mid.refused_again + 1);

    // 3. VELO_COMMIT_GIVE_BACK=0 (`enabled = false`): skips reclaim and fails on attempt 1.
    let (mut attempts3, mut reclaims3) = (0u32, 0u32);
    let res3: Result<u32, windows::core::HRESULT> = retry_once_with(
        false,
        "test-disabled",
        64 * MIB,
        |status_code| is_oom_hresult(*status_code),
        || {
            reclaims3 += 1;
            0
        },
        || {
            attempts3 += 1;
            Err(E_OUTOFMEMORY)
        },
    );
    assert_eq!(res3, Err(E_OUTOFMEMORY));
    assert_eq!((attempts3, reclaims3), (1, 0));

    // 4. Non-OOM error (DXGI_ERROR_DEVICE_REMOVED) never triggers reclaim or retry.
    let (mut attempts4, mut reclaims4) = (0u32, 0u32);
    let res4: Result<u32, windows::core::HRESULT> = retry_once_with(
        true,
        "test-device-removed",
        64 * MIB,
        |status_code| is_oom_hresult(*status_code),
        || {
            reclaims4 += 1;
            0
        },
        || {
            attempts4 += 1;
            Err(DXGI_ERROR_DEVICE_REMOVED)
        },
    );
    assert_eq!(res4, Err(DXGI_ERROR_DEVICE_REMOVED));
    assert_eq!((attempts4, reclaims4), (1, 0));
}

#[test]
fn env_kill_switches_parse_default_on_and_off_words() {
    for off in ["0", "off", "OFF", "false", "no", " 0 "] {
        assert!(
            !parse_trim_enabled(Some(OsStr::new(off))),
            "VELO_VRAM_TRIM={off}"
        );
        assert!(
            !parse_give_back_enabled(Some(OsStr::new(off))),
            "VELO_COMMIT_GIVE_BACK={off}"
        );
    }
    for enabled in [
        None,
        Some("1"),
        Some("on"),
        Some("true"),
        Some("yes"),
        Some("bogus"),
    ] {
        let os = enabled.map(OsStr::new);
        assert!(parse_trim_enabled(os), "VELO_VRAM_TRIM={enabled:?}");
        assert!(
            parse_give_back_enabled(os),
            "VELO_COMMIT_GIVE_BACK={enabled:?}"
        );
    }
}

// =========================================================================
// Tier A.7: Multi-threaded 10-thread concurrency stress test
// =========================================================================

#[test]
fn multithreaded_trim_remake_and_commit_retry_stress() {
    #[derive(Clone)]
    struct Entry {
        used: Arc<AtomicU64>,
        held: Arc<AtomicBool>,
        present: Arc<AtomicBool>,
        bytes: u64,
    }

    let clock = Arc::new(AtomicU64::new(moment(10_000, 10_000)));
    let table: Arc<Vec<Entry>> = Arc::new(
        (0..64u64)
            .map(|index| Entry {
                used: Arc::new(AtomicU64::new(moment(100 + index, 100 + index))),
                held: Arc::new(AtomicBool::new(false)),
                present: Arc::new(AtomicBool::new(true)),
                bytes: 4 * MIB,
            })
            .collect(),
    );
    let table_lock = Arc::new(Mutex::new(()));
    let stop = Arc::new(AtomicBool::new(false));
    let total_evicted = Arc::new(AtomicU64::new(0));
    let total_remade = Arc::new(AtomicU64::new(0));
    let total_recovered = Arc::new(AtomicU64::new(0));

    struct ConcurrentSources {
        clock: Arc<AtomicU64>,
        table: Arc<Vec<Entry>>,
        lock: Arc<Mutex<()>>,
        evicted: Arc<AtomicU64>,
    }

    impl Sources for ConcurrentSources {
        fn now(&self) -> u64 {
            self.clock.load(Ordering::Acquire)
        }

        fn offer(&mut self, millis: u64, frames: u64, candidates: &mut Vec<Candidate>) {
            let Ok(_g) = self.lock.try_lock() else { return };
            let current_time = self.now();
            for (index, e) in self.table.iter().enumerate() {
                if !e.present.load(Ordering::Acquire) {
                    continue;
                }
                let u = e.used.load(Ordering::Acquire);
                if rules::idle(current_time, u, millis, frames) {
                    candidates.push(Candidate {
                        kind: Kind::ALL[index % 3],
                        key: [index as u64, 0],
                        used: u,
                        bytes: e.bytes,
                        held: e.held.load(Ordering::Acquire),
                        back: false,
                    });
                }
            }
        }

        fn let_go(&mut self, _kind: Kind, chosen: &[Candidate]) -> Gone {
            let mut missing = Gone::none();
            let Ok(_g) = self.lock.try_lock() else {
                return missing;
            };
            for item in chosen {
                let e = &self.table[item.key[0] as usize];
                if e.held.load(Ordering::Acquire) || e.used.load(Ordering::Acquire) != item.used {
                    continue;
                }
                if e.present.swap(false, Ordering::AcqRel) {
                    self.evicted.fetch_add(1, Ordering::Relaxed);
                    missing.push(e.bytes, item.key);
                }
            }
            missing
        }
    }

    let mut handles = Vec::new();

    // 6 mutator/reader threads concurrently touching, holding, and remaking entries.
    for thread_id in 0..6u64 {
        let clock = clock.clone();
        let table = table.clone();
        let stop = stop.clone();
        let remade = total_remade.clone();
        handles.push(std::thread::spawn(move || {
            let mut step_n = 0u64;
            while !stop.load(Ordering::Acquire) && step_n < 1_500 {
                step_n += 1;
                let index = ((thread_id * 13 + step_n * 7) as usize) % table.len();
                let e = &table[index];
                let current_time = clock.fetch_add((1u64 << 32) | 1, Ordering::AcqRel);
                e.held.store(true, Ordering::Release);
                e.used.store(current_time, Ordering::Release);
                if !e.present.swap(true, Ordering::AcqRel) {
                    remade.fetch_add(1, Ordering::Relaxed);
                }
                std::thread::yield_now();
                e.held.store(false, Ordering::Release);
            }
        }));
    }

    // 2 proactive trim worker threads stepping at Warm/Critical/Over.
    for wid in 0..2u64 {
        let clock = clock.clone();
        let table = table.clone();
        let lock = table_lock.clone();
        let stop = stop.clone();
        let evicted = total_evicted.clone();
        handles.push(std::thread::spawn(move || {
            let mut current_state = State::new();
            let mut sources = ConcurrentSources {
                clock,
                table,
                lock,
                evicted,
            };
            let allowance = 8 * GIB;
            for index in 0..400u64 {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let pct = match (index + wid) % 3 {
                    0 => 82,
                    1 => 90,
                    _ => 102,
                };
                let load = Load {
                    used: pct * allowance / 100,
                    kept: 0,
                    budget: allowance,
                };
                let _ = step(
                    &mut current_state,
                    Some(load),
                    &mut sources,
                    index % 4 == 0,
                    0,
                );
            }
        }));
    }

    // 2 commit-retry + targeted descriptor-invalidation threads.
    for cid in 0..2u64 {
        let recovered = total_recovered.clone();
        handles.push(std::thread::spawn(move || {
            use windows::Win32::Foundation::E_OUTOFMEMORY;
            for index in 0..300u64 {
                let mut tries = 0u32;
                let resource: Result<u64, windows::core::HRESULT> = retry_once_with(
                    true,
                    "stress-retry",
                    16 * MIB,
                    |status_code| is_oom_hresult(*status_code),
                    || 16 * MIB,
                    || {
                        tries += 1;
                        if tries == 1 {
                            Err(E_OUTOFMEMORY)
                        } else {
                            Ok(index)
                        }
                    },
                );
                assert_eq!(resource, Ok(index));
                recovered.fetch_add(1, Ordering::Relaxed);
                crate::descriptor::stage::texture_trimmed(
                    0x0000_5555_0000_0000 + (cid << 20) + (index << 12),
                    0x0000_5555_0000_0001 + (cid << 20) + (index << 12),
                );
            }
        }));
    }

    for raw_handle in handles {
        raw_handle.join().expect("stress worker must not panic");
    }
    stop.store(true, Ordering::Release);
    assert_eq!(total_recovered.load(Ordering::Relaxed), 600);
    // Zero held entries leaked.
    assert!(
        table
            .iter()
            .all(|this_table| !this_table.held.load(Ordering::Acquire))
    );
}

// =========================================================================
// Tier C: Real NVIDIA Blackwell (GB202) Windows D3D12 Silicon Proof
// =========================================================================

#[cfg(test)]
mod hw_d3d12_tests {
    use super::*;
    use std::mem::ManuallyDrop;
    use std::ptr;
    use std::slice;
    use windows::Win32;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    struct GpuExec {
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        fence_value: u64,
        event: Win32::Foundation::HANDLE,
    }

    impl GpuExec {
        fn new(device: &ID3D12Device) -> Self {
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .expect("CreateCommandQueue");
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .expect("CreateCommandAllocator");
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .expect("CreateCommandList");
                list.Close().expect("Close initial list");
                let fence: ID3D12Fence = device
                    .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                    .expect("CreateFence");
                let event = CreateEventW(None, false, false, None).expect("CreateEventW");
                Self {
                    queue,
                    allocator,
                    list,
                    fence,
                    fence_value: 0,
                    event,
                }
            }
        }

        fn reset(&self) {
            unsafe {
                self.allocator.Reset().expect("allocator Reset");
                self.list.Reset(&self.allocator, None).expect("list Reset");
            }
        }

        fn submit_signal(&mut self) -> u64 {
            unsafe {
                self.list.Close().expect("list Close");
                self.queue
                    .ExecuteCommandLists(&[Some(self.list.clone().into())]);
                self.fence_value += 1;
                self.queue
                    .Signal(&self.fence, self.fence_value)
                    .expect("queue Signal");
                self.fence_value
            }
        }

        fn wait(&self, target: u64) {
            unsafe {
                if self.fence.GetCompletedValue() < target {
                    self.fence
                        .SetEventOnCompletion(target, self.event)
                        .expect("SetEventOnCompletion");
                    assert_eq!(WaitForSingleObject(self.event, 15_000), WAIT_OBJECT_0);
                }
            }
        }

        fn completed(&self) -> u64 {
            unsafe { self.fence.GetCompletedValue() }
        }
    }

    impl Drop for GpuExec {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }

    fn make_committed_buffer(
        device: &ID3D12Device,
        heap_type: D3D12_HEAP_TYPE,
        size: u64,
        current_state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: heap_type,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: size,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    current_state,
                    None,
                    &mut resource,
                )
                .expect("CreateCommittedResource buffer");
        }
        resource.expect("buffer")
    }

    fn make_default_texture_2d(
        device: &ID3D12Device,
        side: u32,
    ) -> (ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u64) {
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(side),
            Height: side,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let mut texture: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut texture,
                )
                .expect("CreateCommittedResource 2D texture");
        }
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        unsafe {
            device.GetCopyableFootprints(
                &descriptor,
                0,
                1,
                0,
                Some(&mut fp),
                None,
                None,
                Some(&mut total),
            );
        }
        (texture.expect("tex"), fp, total)
    }

    fn upload_and_readback_2d(
        device: &ID3D12Device,
        exec: &mut GpuExec,
        texture: &ID3D12Resource,
        footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        total: u64,
        pattern: &[u8],
    ) -> Vec<u8> {
        let upload = make_committed_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            total,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let readback = make_committed_buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            total,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        unsafe {
            let mut pointer = ptr::null_mut();
            upload.Map(0, None, Some(&mut pointer)).expect("Map upload");
            ptr::copy_nonoverlapping(pattern.as_ptr(), pointer.cast::<u8>(), pattern.len());
            upload.Unmap(0, None);

            exec.reset();
            let target_texture = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(texture.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let source_buffer = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(upload.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: *footprint,
                },
            };
            exec.list
                .CopyTextureRegion(&target_texture, 0, 0, 0, &source_buffer, None);
            let _ = ManuallyDrop::into_inner(target_texture.pResource);
            let _ = ManuallyDrop::into_inner(source_buffer.pResource);

            let to_source = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: ManuallyDrop::new(Some(texture.clone())),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            };
            exec.list.ResourceBarrier(slice::from_ref(&to_source));
            let nested = ManuallyDrop::into_inner(to_source.Anonymous.Transition);
            let _ = ManuallyDrop::into_inner(nested.pResource);

            let target_rb = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(readback.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: *footprint,
                },
            };
            let source_texture = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(texture.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            exec.list
                .CopyTextureRegion(&target_rb, 0, 0, 0, &source_texture, None);
            let _ = ManuallyDrop::into_inner(target_rb.pResource);
            let _ = ManuallyDrop::into_inner(source_texture.pResource);

            let fence = exec.submit_signal();
            exec.wait(fence);

            let mut output = vec![0u8; pattern.len()];
            let mut rptr = ptr::null_mut();
            readback
                .Map(0, None, Some(&mut rptr))
                .expect("Map readback");
            ptr::copy_nonoverlapping(rptr.cast::<u8>(), output.as_mut_ptr(), output.len());
            readback.Unmap(0, None);
            output
        }
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_vram_governor_returns_wddm_vram_on_blackwell() {
        let host = crate::host::host().expect("real D3D12 host device");
        let [budget_bytes, baseline_used, ..] = host
            .video_memory()
            .expect("IDXGIAdapter3::QueryVideoMemoryInfo");
        let mut exec = GpuExec::new(&host.device);

        // Allocate 6 x 64 MiB = 384 MiB of real DEFAULT-heap VRAM (4 placed in ID3D12Heaps + 2 committed)
        // and touch them with a real GPU copy so WDDM commits every page into local GPU memory.
        struct SlabEntry {
            key: u64,
            used: u64,
            bytes: u64,
            resource: Option<ID3D12Resource>,
            heap: Option<ID3D12Heap>,
        }

        const SLAB_BYTES: u64 = 64 * MIB;
        const SLAB_COUNT: u64 = 6;
        let old_ts = moment(10, 10);
        let now_ts = moment(50_000, 50_000);
        let scratch_upload = make_committed_buffer(
            &host.device,
            D3D12_HEAP_TYPE_UPLOAD,
            4096,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );

        let mut slabs = Vec::new();
        exec.reset();
        for index in 0..SLAB_COUNT {
            if index < 4 {
                let mut heap: Option<ID3D12Heap> = None;
                let hdesc = D3D12_HEAP_DESC {
                    SizeInBytes: SLAB_BYTES,
                    Properties: D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    Alignment: 65536,
                    Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                };
                unsafe { host.device.CreateHeap(&hdesc, &mut heap) }.expect("CreateHeap 64 MiB");
                let heap = heap.expect("heap");
                let mut buffer: Option<ID3D12Resource> = None;
                let rdesc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: SLAB_BYTES,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                unsafe {
                    host.device
                        .CreatePlacedResource(
                            &heap,
                            0,
                            &rdesc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut buffer,
                        )
                        .expect("CreatePlacedResource 64 MiB");
                }
                let buffer = buffer.expect("placed buf");
                unsafe {
                    exec.list
                        .CopyBufferRegion(&buffer, 0, &scratch_upload, 0, 4096)
                };
                slabs.push(SlabEntry {
                    key: index + 1,
                    used: old_ts + index,
                    bytes: SLAB_BYTES,
                    resource: Some(buffer),
                    heap: Some(heap),
                });
            } else {
                let buffer = make_committed_buffer(
                    &host.device,
                    D3D12_HEAP_TYPE_DEFAULT,
                    SLAB_BYTES,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                unsafe {
                    exec.list
                        .CopyBufferRegion(&buffer, 0, &scratch_upload, 0, 4096)
                };
                slabs.push(SlabEntry {
                    key: index + 1,
                    used: old_ts + index,
                    bytes: SLAB_BYTES,
                    resource: Some(buffer),
                    heap: None,
                });
            }
        }
        let fence = exec.submit_signal();
        exec.wait(fence);

        // Read WDDM CurrentUsage after real GPU resident commitment.
        let mut loaded_used = baseline_used;
        for _ in 0..10 {
            loaded_used = host.video_memory().expect("QueryVideoMemoryInfo loaded")[1];
            if loaded_used >= baseline_used + 300 * MIB {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        struct D3d12Sources {
            now: u64,
            slabs: Vec<SlabEntry>,
            released_heaps: u64,
        }
        impl Sources for D3d12Sources {
            fn now(&self) -> u64 {
                self.now
            }
            fn offer(&mut self, millis: u64, frames: u64, candidates: &mut Vec<Candidate>) {
                for slab in &self.slabs {
                    if slab.resource.is_some() && rules::idle(self.now, slab.used, millis, frames) {
                        candidates.push(Candidate {
                            kind: if slab.heap.is_some() {
                                Kind::Mips
                            } else {
                                Kind::Shadow
                            },
                            key: [slab.key, 0],
                            used: slab.used,
                            bytes: slab.bytes,
                            held: false,
                            back: false,
                        });
                    }
                }
            }
            fn let_go(&mut self, _kind: Kind, chosen: &[Candidate]) -> Gone {
                let mut missing = Gone::none();
                for item in chosen {
                    if let Some(this_slabs) =
                        self.slabs.iter_mut().find(|slab| slab.key == item.key[0])
                    {
                        if let Some(res) = this_slabs.resource.take() {
                            missing.push(this_slabs.bytes, res);
                        }
                    }
                }
                missing
            }
            fn release_empty_heaps(&mut self, tier: Tier, _freed_bytes: u64) -> u64 {
                let mut reclaimed = 0u64;
                if tier >= Tier::Warm {
                    for slab in &mut self.slabs {
                        if slab.resource.is_none() && slab.heap.is_some() {
                            drop(slab.heap.take());
                            self.released_heaps += 1;
                            reclaimed = reclaimed.saturating_add(slab.bytes);
                        }
                    }
                }
                reclaimed
            }
        }

        let mut sources = D3d12Sources {
            now: now_ts,
            slabs,
            released_heaps: 0,
        };
        let mut current_state = State::new();
        // Drive governor at Tier::Over with byte goal >= 384 MiB so all 6 cold slabs (384 MiB)
        // are evicted in a single pass and all 4 backing ID3D12Heaps are released to WDDM.
        let synthetic_budget = 512 * MIB;
        let load = Load {
            used: 1024 * MIB,
            kept: 0,
            budget: synthetic_budget,
        };
        let tick = step(&mut current_state, Some(load), &mut sources, true, 0);
        crate::host::drain_completed_retired();
        assert!(tick.passed);
        assert_eq!(tick.total_objects(), SLAB_COUNT);
        assert_eq!(tick.total_bytes(), SLAB_COUNT * SLAB_BYTES);
        assert_eq!(
            sources.released_heaps, 4,
            "all 4 empty ID3D12Heaps must be released back to WDDM"
        );

        // Poll WDDM QueryVideoMemoryInfo for OS accounting settle.
        let mut after_used = loaded_used;
        for _ in 0..20 {
            after_used = host
                .video_memory()
                .expect("QueryVideoMemoryInfo after trim")[1];
            if loaded_used.saturating_sub(after_used) >= 300 * MIB {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        let reclaimed_bytes = loaded_used.saturating_sub(after_used);
        let reason = unsafe { host.device.GetDeviceRemovedReason() };
        println!(
            "BLACKWELL_WDDM_PROOF: budget_mib={} baseline_mib={} loaded_mib={} after_trim_mib={} reclaimed_mib={} heaps_released={} device_removed_reason={:?}",
            budget_bytes >> 20,
            baseline_used >> 20,
            loaded_used >> 20,
            after_used >> 20,
            reclaimed_bytes >> 20,
            sources.released_heaps,
            reason,
        );
        assert!(reason.is_ok(), "D3D12 device removed: {reason:?}");
        assert!(
            loaded_used >= baseline_used + 256 * MIB,
            "expected >=256 MiB local VRAM increase on allocation (baseline={} MiB, loaded={} MiB)",
            baseline_used >> 20,
            loaded_used >> 20,
        );
        assert!(
            reclaimed_bytes >= 256 * MIB,
            "expected >=256 MiB measurable WDDM CurrentUsage drop after trim+heap release (loaded={} MiB, after={} MiB, reclaimed={} MiB)",
            loaded_used >> 20,
            after_used >> 20,
            reclaimed_bytes >> 20,
        );
    }

    #[test]
    #[ignore = "requires D3D12"]
    fn d3d12_inflight_gpu_fence_guards_trim_then_remake_reads_bit_exact() {
        let host = crate::host::host().expect("real D3D12 host device");
        let mut exec = GpuExec::new(&host.device);

        const SIDE: u32 = 256;
        let (tex1, fp, total) = make_default_texture_2d(&host.device, SIDE);
        let backing_cpu: Vec<u8> = (0..total as usize)
            .map(|index| match index % 4 {
                0 => 0x3C,
                1 => 0xC3,
                2 => 0x5A,
                _ => 0xA5,
            })
            .collect();

        // Phase 1: Upload + keep GPU command list in-flight (fence uncompleted, handle held).
        let readback1 =
            upload_and_readback_2d(&host.device, &mut exec, &tex1, &fp, total, &backing_cpu);
        assert_eq!(
            readback1, backing_cpu,
            "Phase 1 initial GPU readback must be bit-exact"
        );

        // Record a real command list referencing `tex1`, signal fence `inflight_fence`, and hold COM ref.
        let held_texture = Arc::new(tex1);
        exec.reset();
        let probe_rb = make_committed_buffer(
            &host.device,
            D3D12_HEAP_TYPE_READBACK,
            total,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        unsafe {
            let target_rb = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(probe_rb.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: fp,
                },
            };
            let source_texture = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some((*held_texture).clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            exec.list
                .CopyTextureRegion(&target_rb, 0, 0, 0, &source_texture, None);
            let _ = ManuallyDrop::into_inner(target_rb.pResource);
            let _ = ManuallyDrop::into_inner(source_texture.pResource);
        }
        let inflight_fence = exec.submit_signal();
        let list_hold = held_texture.clone(); // Simulates open submission / list reference.

        struct TexSlot {
            now: u64,
            used: u64,
            bytes: u64,
            addr: u64,
            tex: Option<Arc<ID3D12Resource>>,
            last_fence: u64,
            completed_fence: u64,
            trimmed_at: u64,
        }
        impl Sources for TexSlot {
            fn now(&self) -> u64 {
                self.now
            }
            fn offer(&mut self, millis: u64, frames: u64, candidates: &mut Vec<Candidate>) {
                let Some(texture) = &self.tex else { return };
                if !rules::idle(self.now, self.used, millis, frames) {
                    return;
                }
                let retained = Arc::strong_count(texture) > 1
                    || crate::host::references(texture.as_ref()) > 1
                    || self.completed_fence < self.last_fence;
                candidates.push(Candidate {
                    kind: Kind::Texture,
                    key: [self.addr, 0],
                    used: self.used,
                    bytes: self.bytes,
                    held: retained,
                    back: false,
                });
            }
            fn let_go(&mut self, _kind: Kind, chosen: &[Candidate]) -> Gone {
                let mut missing = Gone::none();
                for item in chosen {
                    if item.key[0] != self.addr {
                        continue;
                    }
                    let can_drop = self.tex.as_ref().is_some_and(|texture| {
                        Arc::strong_count(texture) == 1
                            && crate::host::references(texture.as_ref()) == 1
                            && self.completed_fence >= self.last_fence
                    });
                    if can_drop && let Some(texture) = self.tex.take() {
                        self.trimmed_at = self.now;
                        crate::descriptor::stage::texture_trimmed(self.addr, self.addr + 1);
                        missing.push(self.bytes, texture);
                    }
                }
                missing
            }
        }

        let address = 0x0000_8888_1234_0000u64;
        let _staged = crate::descriptor::stage::test_placed_record(address);
        let mut slot = TexSlot {
            now: moment(50_000, 50_000),
            used: moment(10, 10),
            bytes: total,
            addr: address,
            tex: Some(held_texture),
            last_fence: inflight_fence,
            completed_fence: 0, // GPU fence not completed yet
            trimmed_at: 0,
        };
        let mut current_state = State::new();
        let over = Load {
            used: 1024 * MIB,
            kept: 0,
            budget: 1000 * MIB,
        };

        // Attempt aggressive Tier::Over trim while in-flight & held -> MUST NOT evict!
        let tick_inflight = step(&mut current_state, Some(over), &mut slot, true, 0);
        assert_eq!(
            tick_inflight.total_objects(),
            0,
            "in-flight / held GPU texture MUST NOT be trimmed"
        );
        assert!(slot.tex.is_some());

        // Complete GPU fence and verify Phase 1 in-flight readback succeeded cleanly.
        exec.wait(inflight_fence);
        let mut rb_inflight = vec![0u8; backing_cpu.len()];
        unsafe {
            let mut null_mut_result = ptr::null_mut();
            probe_rb
                .Map(0, None, Some(&mut null_mut_result))
                .expect("Map probe_rb");
            ptr::copy_nonoverlapping(
                null_mut_result.cast::<u8>(),
                rb_inflight.as_mut_ptr(),
                rb_inflight.len(),
            );
            probe_rb.Unmap(0, None);
        }
        assert_eq!(
            rb_inflight, backing_cpu,
            "in-flight GPU copy must complete bit-exact"
        );

        // Phase 2a: Even after GPU fence completes, a still-held handle (`list_hold`) must spare it.
        slot.completed_fence = exec.completed();
        let tick_still_held = step(&mut current_state, Some(over), &mut slot, true, 0);
        assert_eq!(
            tick_still_held.total_objects(),
            0,
            "held handle must still spare texture after fence completes"
        );
        assert!(slot.tex.is_some());

        // Phase 2b: Release list hold -> COM refcount == 1 and Arc::strong_count == 1 ->
        // governor trims cleanly without bumping global stage::SEQ.
        drop(list_hold);
        drop(probe_rb);
        let com_refs = crate::host::references(slot.tex.as_ref().unwrap().as_ref());
        assert_eq!(
            com_refs, 1,
            "unheld ID3D12Resource must have COM refcount 1 before trim"
        );
        let sequence_before = crate::descriptor::stage::seq();
        let tick_trim = step(&mut current_state, Some(over), &mut slot, true, 0);
        crate::host::drain_completed_retired();
        assert_eq!(
            tick_trim.total_objects(),
            1,
            "post-fence unheld cold texture must trim"
        );
        assert!(slot.tex.is_none());
        assert_eq!(
            crate::descriptor::stage::seq(),
            sequence_before,
            "trim must NOT bump global stage::SEQ"
        );
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());

        // Phase 3: Remake from live CPU backing bytes, record made_again, and verify bit-exact GPU readback!
        let made_before = crate::cardmem::trim::stats().made_again[Kind::Texture as usize];
        let (tex2, fp2, total2) = make_default_texture_2d(&host.device, SIDE);
        assert_eq!(total2, total);
        made_again_at(Kind::Texture, slot.trimmed_at, slot.now + 10);
        let readback2 =
            upload_and_readback_2d(&host.device, &mut exec, &tex2, &fp2, total2, &backing_cpu);
        assert_eq!(
            readback2, backing_cpu,
            "Phase 3 post-trim remake GPU readback must be 100% bit-exact"
        );
        let made_after = crate::cardmem::trim::stats().made_again[Kind::Texture as usize];
        assert_eq!(made_after, made_before + 1);
        let reason = unsafe { host.device.GetDeviceRemovedReason() };
        println!(
            "BLACKWELL_FENCE_REMAKE_PROOF: inflight_trimmed=0 post_fence_trimmed=1 seq_unchanged=true remake_bytes={} bit_exact=true made_again_delta=1 device_removed_reason={:?}",
            total2, reason,
        );
        assert!(
            reason.is_ok(),
            "D3D12 device removed after remake: {reason:?}"
        );
    }
}
