use crate::line::Line;

pub const SPARK_FRAMES: usize = 60;
pub const LOW_WINDOW: usize = 600;
const WORST_MAX: usize = LOW_WINDOW / 100;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameSample {
    pub frame_ms: f32,
    pub gpu_ms: Option<f32>,
    pub cpu_ms: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FgHealth {
    Off,
    Active,
    Paused,
    Fallback,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HudCorner {
    TopLeft,
    #[default]
    TopRight,
    TopCenter,
    BottomLeft,
    BottomRight,
}

impl HudCorner {
    pub fn from_sides(right: bool, bottom: bool) -> Self {
        match (right, bottom) {
            (false, false) => Self::TopLeft,
            (true, false) => Self::TopRight,
            (false, true) => Self::BottomLeft,
            (true, true) => Self::BottomRight,
        }
    }

    pub fn is_right(self) -> bool {
        matches!(self, Self::TopRight | Self::BottomRight)
    }

    pub fn is_center(self) -> bool {
        matches!(self, Self::TopCenter)
    }

    pub fn is_bottom(self) -> bool {
        matches!(self, Self::BottomLeft | Self::BottomRight)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PerfStatus {
    pub fg: FgHealth,
    pub fg_factor: u8,
    pub fg_name: &'static str,
    pub upscaler: &'static str,
    pub rt: bool,
    pub hdr: bool,
    pub reflex_cap_fps: u16,
    pub vram_used_gb: f32,
    pub vram_total_gb: f32,
    pub ram_used_gb: f32,
    pub specs: Line<128>,
    pub hud_corner: HudCorner,
}

impl Default for PerfStatus {
    fn default() -> Self {
        Self {
            fg: FgHealth::Off,
            fg_factor: 1,
            fg_name: "",
            upscaler: "",
            rt: false,
            hdr: false,
            reflex_cap_fps: 0,
            vram_used_gb: 0.0,
            vram_total_gb: 0.0,
            ram_used_gb: 0.0,
            specs: Line::new(),
            hud_corner: HudCorner::TopRight,
        }
    }
}

/// Returns `Some((base_fps, output_fps))` when frame generation is actively multiplying frames.
pub fn base_and_output_fps(statistics: &PerfStats, status: &PerfStatus) -> Option<(f32, f32)> {
    if statistics.samples > 0
        && status.fg == FgHealth::Active
        && status.fg_factor > 1
        && statistics.fps.is_finite()
        && statistics.fps > 0.0
    {
        let output = statistics.fps;
        let base = output / f32::from(status.fg_factor);
        Some((base, output))
    } else {
        None
    }
}

/// Returns `Some((base_low1_fps, output_low1_fps))` when frame generation is actively multiplying frames.
pub fn base_and_output_low1_fps(statistics: &PerfStats, status: &PerfStatus) -> Option<(f32, f32)> {
    if status.fg == FgHealth::Active
        && status.fg_factor > 1
        && statistics.low1_fps.is_finite()
        && statistics.low1_fps > 0.0
    {
        let output = statistics.low1_fps;
        let base = output / f32::from(status.fg_factor);
        Some((base, output))
    } else {
        None
    }
}

impl PerfStatus {
    pub fn vram_fraction(&self) -> f32 {
        if self.vram_total_gb > 0.0 {
            (self.vram_used_gb / self.vram_total_gb).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PerfStats {
    pub samples: usize,
    pub fps: f32,
    pub frame_ms: f32,
    pub gpu_ms: Option<f32>,
    pub cpu_ms: f32,
    pub low1_fps: f32,
    pub jitter_ms: f32,
}

#[derive(Clone, Debug)]
pub struct Telemetry {
    ring: [FrameSample; LOW_WINDOW],
    head: usize,
    len: usize,
}

impl Default for Telemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl Telemetry {
    pub fn new() -> Self {
        Self {
            ring: [FrameSample::default(); LOW_WINDOW],
            head: 0,
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    pub fn push_frame_sample(&mut self, frame_sample: FrameSample) {
        let succeeded = |amount: f32| amount.is_finite() && amount >= 0.0;
        if !(succeeded(frame_sample.frame_ms)
            && frame_sample.frame_ms > 0.0
            && frame_sample.gpu_ms.is_none_or(succeeded)
            && succeeded(frame_sample.cpu_ms))
        {
            return;
        }
        self.ring[self.head] = frame_sample;
        self.head = (self.head + 1) % LOW_WINDOW;
        self.len = (self.len + 1).min(LOW_WINDOW);
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn recent(&self, age: usize) -> Option<FrameSample> {
        (age < self.len).then(|| self.ring[(self.head + LOW_WINDOW - 1 - age) % LOW_WINDOW])
    }

    pub fn spark(&self, output: &mut [f32; SPARK_FRAMES]) -> usize {
        let n = self.len.min(SPARK_FRAMES);
        for (index, slot) in output.iter_mut().take(n).enumerate() {
            *slot = self
                .recent(n - 1 - index)
                .map_or(0.0, |value| value.frame_ms);
        }
        n
    }

    pub fn stats(&self) -> PerfStats {
        let n = self.len.min(SPARK_FRAMES);
        if n == 0 {
            return PerfStats::default();
        }
        let (mut frame, mut gpu, mut cpu, mut jitter) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let mut gpu_samples = 0;
        let mut cpu_samples = 0;
        let mut previous: Option<f32> = None;
        for age in (0..n).rev() {
            let s = self.ring[(self.head + LOW_WINDOW - 1 - age) % LOW_WINDOW];
            frame += s.frame_ms as f64;
            if let Some(gpu_millis) = s.gpu_ms {
                gpu += f64::from(gpu_millis);
                gpu_samples += 1;
            }
            if s.cpu_ms > 0.0 {
                cpu += f64::from(s.cpu_ms);
                cpu_samples += 1;
            }
            if let Some(this_previous) = previous {
                jitter += (s.frame_ms - this_previous).abs() as f64;
            }
            previous = Some(s.frame_ms);
        }
        let clamp_result = self.len.div_ceil(100).clamp(1, WORST_MAX);
        let mut worst = [0.0f32; WORST_MAX];
        for age in 0..self.len {
            let frame_millis = self.ring[(self.head + LOW_WINDOW - 1 - age) % LOW_WINDOW].frame_ms;
            if frame_millis > worst[clamp_result - 1] {
                let mut i = clamp_result - 1;
                while i > 0 && worst[i - 1] < frame_millis {
                    worst[i] = worst[i - 1];
                    i -= 1;
                }
                worst[i] = frame_millis;
            }
        }
        let worst_mean = worst[..clamp_result]
            .iter()
            .map(|&item| item as f64)
            .sum::<f64>()
            / clamp_result as f64;
        let mean = frame / n as f64;
        PerfStats {
            samples: self.len,
            fps: (1000.0 / mean) as f32,
            frame_ms: mean as f32,
            gpu_ms: (gpu_samples > 0).then(|| (gpu / f64::from(gpu_samples)) as f32),
            cpu_ms: (cpu / f64::from(cpu_samples.max(1))) as f32,
            low1_fps: (1000.0 / worst_mean) as f32,
            jitter_ms: if n > 1 {
                (jitter / (n - 1) as f64) as f32
            } else {
                0.0
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(millis: f32) -> FrameSample {
        FrameSample {
            frame_ms: millis,
            gpu_ms: Some(millis * 0.8),
            cpu_ms: millis * 0.6,
        }
    }

    #[test]
    fn fps_is_the_mean_of_the_last_sixty_frames() {
        let mut telemetry = Telemetry::new();
        for _ in 0..100 {
            telemetry.push_frame_sample(sample(40.0));
        }
        for _ in 0..60 {
            telemetry.push_frame_sample(sample(10.0));
        }
        let statistics_result = telemetry.stats();
        assert!((statistics_result.fps - 100.0).abs() < 1e-3);
        assert_eq!(statistics_result.gpu_ms, Some(8.0));
        assert!((statistics_result.cpu_ms - 6.0).abs() < 1e-3);
        assert_eq!(statistics_result.jitter_ms, 0.0);
    }

    #[test]
    fn unknown_gpu_time_keeps_the_frame_and_is_excluded_from_the_gpu_mean() {
        let mut telemetry = Telemetry::new();
        telemetry.push_frame_sample(FrameSample {
            gpu_ms: None,
            ..sample(10.0)
        });
        let mut spark = [0.0; SPARK_FRAMES];
        assert_eq!(telemetry.spark(&mut spark), 1);
        assert_eq!(spark[0], 10.0);
        assert_eq!(telemetry.stats().gpu_ms, None);

        telemetry.push_frame_sample(sample(20.0));
        assert_eq!(telemetry.stats().frame_ms, 15.0);
        assert_eq!(telemetry.stats().gpu_ms, Some(16.0));
    }

    #[test]
    fn one_percent_low_uses_the_worst_frames_of_the_window() {
        let mut telemetry = Telemetry::new();
        for index in 0..LOW_WINDOW {
            telemetry.push_frame_sample(sample(if index % 100 == 7 { 50.0 } else { 10.0 }));
        }
        let statistics_result = telemetry.stats();
        assert!(
            (statistics_result.low1_fps - 20.0).abs() < 1e-3,
            "{}",
            statistics_result.low1_fps
        );
        telemetry.push_frame_sample(sample(100.0));
        let statistics_result = telemetry.stats();
        let expected = 1000.0 / ((100.0 + 5.0 * 50.0) / 6.0);
        assert!(
            (statistics_result.low1_fps - expected).abs() < 1e-3,
            "{}",
            statistics_result.low1_fps
        );
    }

    #[test]
    fn the_ring_wraps_and_the_spark_is_oldest_first() {
        let mut telemetry = Telemetry::new();
        for index in 0..(LOW_WINDOW + 10) {
            telemetry.push_frame_sample(sample(index as f32 + 1.0));
        }
        assert_eq!(telemetry.len(), LOW_WINDOW);
        let mut output = [0.0; SPARK_FRAMES];
        assert_eq!(telemetry.spark(&mut output), SPARK_FRAMES);
        let newest = (LOW_WINDOW + 10) as f32;
        assert_eq!(output[SPARK_FRAMES - 1], newest);
        assert_eq!(output[0], newest - (SPARK_FRAMES as f32 - 1.0));
        assert_eq!(telemetry.recent(0).unwrap().frame_ms, newest);
    }

    #[test]
    fn garbage_samples_are_ignored() {
        let mut telemetry = Telemetry::new();
        for millis in [f32::NAN, f32::INFINITY, -1.0, 0.0] {
            telemetry.push_frame_sample(sample(millis));
        }
        telemetry.push_frame_sample(FrameSample {
            frame_ms: 10.0,
            gpu_ms: Some(f32::NAN),
            cpu_ms: 1.0,
        });
        assert!(telemetry.is_empty());
        assert_eq!(telemetry.stats(), PerfStats::default());
    }

    #[test]
    fn clearing_drops_stalls_and_unknown_cpu_samples_do_not_reduce_the_mean() {
        let mut telemetry = Telemetry::new();
        telemetry.push_frame_sample(sample(330.0));
        telemetry.clear();
        assert!(telemetry.is_empty());
        telemetry.push_frame_sample(FrameSample {
            frame_ms: 10.0,
            ..Default::default()
        });
        telemetry.push_frame_sample(sample(10.0));
        assert_eq!(telemetry.stats().cpu_ms, 6.0);
        assert_eq!(telemetry.stats().low1_fps, 100.0);
    }

    #[test]
    fn a_short_history_still_reports() {
        let mut telemetry = Telemetry::new();
        telemetry.push_frame_sample(sample(20.0));
        let statistics_result = telemetry.stats();
        assert_eq!(statistics_result.samples, 1);
        assert!((statistics_result.fps - 50.0).abs() < 1e-3);
        assert!((statistics_result.low1_fps - 50.0).abs() < 1e-3);
    }
}
