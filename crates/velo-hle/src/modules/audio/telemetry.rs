//! Audio-only counters. Updates never log, allocate, or wait for the reporter.

use std::env;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread;
use std::thread::Builder;
use std::time::Duration;

#[derive(Default)]
pub(in crate::modules) struct Counter(AtomicU64);

impl Counter {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub(in crate::modules) fn hit(&self) {
        self.0.fetch_add(1, Relaxed);
    }

    fn take(&self) -> u64 {
        self.0.swap(0, Relaxed)
    }
}

pub(in crate::modules) struct Timing {
    count: Counter,
    max_us: AtomicU64,
}

impl Timing {
    const fn new() -> Self {
        Self {
            count: Counter::new(),
            max_us: AtomicU64::new(0),
        }
    }

    pub(in crate::modules) fn record(&self, micros: u64) {
        self.max_us.fetch_max(micros, Relaxed);
        self.count.hit();
    }

    fn take(&self) -> (u64, u64) {
        (self.count.take(), self.max_us.swap(0, Relaxed))
    }
}

pub(in crate::modules) static PACER_OVERSHOOT: Timing = Timing::new();
pub(in crate::modules) static PACER_HIGH_RES: Counter = Counter::new();
pub(in crate::modules) static PACER_HOST_SLEEP: Counter = Counter::new();
pub(in crate::modules) static MIXER_GAP: Timing = Timing::new();
pub(in crate::modules) static DSP_BLOCKED: Timing = Timing::new();
pub(in crate::modules) static OPUS_BLOCKED: Timing = Timing::new();
pub(in crate::modules) static OPUS_PENDING: Counter = Counter::new();
pub(super) static XMA_RING_SHORT: Counter = Counter::new();
pub(super) static SPATIAL_UPDATES: Counter = Counter::new();
pub(super) static SPATIAL_ZERO_FRAMES: Counter = Counter::new();
pub(super) static SPATIAL_PCM_OBSERVED: Counter = Counter::new();
pub(super) static SPATIAL_PCM_ZERO: Counter = Counter::new();
pub(super) static SPATIAL_BEGIN_ERROR: Counter = Counter::new();
pub(super) static SPATIAL_END_ERROR: Counter = Counter::new();
pub(super) static SPATIAL_GAP: Timing = Timing::new();
pub(super) static SPATIAL_LATE_UPDATE: Timing = Timing::new();

pub(super) fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if let Err(error) = Builder::new()
            .name("velo audio diagnostics".into())
            .spawn(|| {
                let periodic = ["VELO_AUDIO_TIMING", "VELO_AUDIO_TELEMETRY"]
                    .iter()
                    .any(|lookup_key| env::var(lookup_key).is_ok_and(|value| value.trim() == "1"));
                loop {
                    thread::sleep(Duration::from_secs(10));
                    report(periodic);
                }
            })
        {
            tracing::warn!(%error, "audio diagnostics reporter unavailable");
        }
    });
}

fn report(periodic: bool) {
    let pacer_hr = PACER_HIGH_RES.take();
    let pacer_sleep = PACER_HOST_SLEEP.take();
    let (pacer_late, pacer_max_us) = PACER_OVERSHOOT.take();
    let (mixer_gaps, mixer_gap_max_us) = MIXER_GAP.take();
    let (dsp_waits, dsp_wait_max_us) = DSP_BLOCKED.take();
    let (opus_waits, opus_wait_max_us) = OPUS_BLOCKED.take();
    let opus_busy_polls = OPUS_PENDING.take();
    let xma_short_reads = XMA_RING_SHORT.take();
    let spatial_updates = SPATIAL_UPDATES.take();
    let spatial_zero_frames = SPATIAL_ZERO_FRAMES.take();
    let spatial_pcm_cycles = SPATIAL_PCM_OBSERVED.take();
    let spatial_zero_pcm_cycles = SPATIAL_PCM_ZERO.take();
    let spatial_begin_errors = SPATIAL_BEGIN_ERROR.take();
    let spatial_end_errors = SPATIAL_END_ERROR.take();
    let (spatial_gaps, spatial_gap_max_us) = SPATIAL_GAP.take();
    let (spatial_late_updates, spatial_update_max_us) = SPATIAL_LATE_UPDATE.take();
    if periodic
        || mixer_gaps > 0
        || pacer_sleep > 0
        || pacer_max_us >= 4_000
        || xma_short_reads > 0
        || spatial_zero_frames > 0
        || spatial_begin_errors > 0
        || spatial_end_errors > 0
        || spatial_gaps > 0
        || spatial_late_updates > 0
    {
        tracing::info!(
            window_s = 10,
            pacer_hr,
            pacer_sleep,
            pacer_late,
            pacer_max_us,
            mixer_gaps,
            mixer_gap_max_us,
            dsp_waits,
            dsp_wait_max_us,
            opus_waits,
            opus_wait_max_us,
            opus_busy_polls,
            xma_short_reads,
            spatial_updates,
            spatial_zero_frames,
            spatial_pcm_cycles,
            spatial_zero_pcm_cycles,
            spatial_begin_errors,
            spatial_end_errors,
            spatial_gaps,
            spatial_gap_max_us,
            spatial_late_updates,
            spatial_update_max_us,
            "audio diagnostics"
        );
    }
}
