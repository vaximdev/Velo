use crate::theme::SpringToken;

pub const SETTLE_DISTANCE_PX: f64 = 0.5;
pub const SETTLE_SPEED_PX_S: f64 = 5.0;
pub const SNAP_GAP_S: f64 = 0.100;
const CRITICAL_EPSILON: f64 = 1e-9;
const HYPERBOLIC_LIMIT: f64 = 40.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub x0: f64,
    pub v0: f64,
    pub target: f64,
    pub k: f64,
    pub zeta: f64,
    pub t0: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringState {
    pub x: f64,
    pub v: f64,
}

impl Spring {
    pub fn at_rest(x: f64, token: SpringToken, amount: f64) -> Self {
        Self {
            x0: x,
            v0: 0.0,
            target: x,
            k: token.k,
            zeta: token.zeta,
            t0: amount,
        }
    }

    pub fn eval(&self, current_time: f64) -> SpringState {
        let t = (current_time - self.t0).max(0.0);
        let w = self.k.sqrt();
        let a = self.zeta * w;
        let d = self.x0 - self.target;
        let (c, s, decay) = self.basis(a, t);
        SpringState {
            x: self.target + decay * (d * c + (self.v0 + a * d) * s),
            v: decay * (self.v0 * c - (a * self.v0 + self.k * d) * s),
        }
    }

    fn basis(&self, amount: f64, this_amount: f64) -> (f64, f64, f64) {
        let disc = self.k - amount * amount;
        if self.zeta == 1.0 || disc.abs() < CRITICAL_EPSILON {
            return (1.0, this_amount, (-amount * this_amount).exp());
        }
        if self.zeta < 1.0 {
            let sqrt_result = disc.sqrt();
            let bt = sqrt_result * this_amount;
            let s = if bt.abs() < 1e-6 {
                this_amount * (1.0 - bt * bt / 6.0)
            } else {
                bt.sin() / sqrt_result
            };
            return (bt.cos(), s, (-amount * this_amount).exp());
        }
        let sqrt_result = (-disc).sqrt();
        let bt = sqrt_result * this_amount;
        if bt > HYPERBOLIC_LIMIT {
            let grow = ((sqrt_result - amount) * this_amount).exp() * 0.5;
            return (grow, grow / sqrt_result, 1.0);
        }
        let s = if bt < 1e-6 {
            this_amount * (1.0 + bt * bt / 6.0)
        } else {
            bt.sinh() / sqrt_result
        };
        (bt.cosh(), s, (-amount * this_amount).exp())
    }

    pub fn retarget(&mut self, target: f64, t_event: f64) {
        let current_state = self.eval(t_event);
        self.x0 = current_state.x;
        self.v0 = current_state.v;
        self.t0 = t_event;
        self.target = target;
    }

    pub fn is_settled(&self, current_time: f64) -> bool {
        let eval_result = self.eval(current_time);
        (eval_result.x - self.target).abs() < SETTLE_DISTANCE_PX
            && eval_result.v.abs() < SETTLE_SPEED_PX_S
    }

    pub fn sample(&mut self, current_time: f64, previous_display: Option<f64>) -> f64 {
        let gap = previous_display
            .map(|this_previous_display| current_time - this_previous_display)
            .unwrap_or(0.0);
        if gap > SNAP_GAP_S || self.is_settled(current_time) {
            *self = Spring::at_rest(
                self.target,
                SpringToken {
                    name: "",
                    k: self.k,
                    zeta: self.zeta,
                },
                current_time,
            );
            return self.target;
        }
        self.eval(current_time).x
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetargetEvent {
    pub t: f64,
    pub target: f64,
}

pub fn reference_trace(
    token: SpringToken,
    begin: f64,
    events: &[RetargetEvent],
    hz: f64,
    duration: f64,
) -> Vec<f64> {
    let mut spring = Spring::at_rest(begin, token, 0.0);
    let mut waiting = events.iter().peekable();
    let steps = (duration * hz).round() as usize;
    let mut output = Vec::with_capacity(steps + 1);
    for index in 0..=steps {
        let t = index as f64 / hz;
        while let Some(e) = waiting.next_if(|e| e.t <= t) {
            spring.retarget(e.target, e.t);
        }
        output.push(spring.eval(t).x);
    }
    output
}

pub fn interpolate_trace(trace: &[f64], hz: f64, amount: f64) -> f64 {
    let f = amount * hz;
    let i = (f.floor() as usize).min(trace.len() - 2);
    let frac = f - i as f64;
    trace[i] + (trace[i + 1] - trace[i]) * frac
}

#[derive(Clone, Copy, Debug)]
pub struct Lcg(pub u64);

impl Lcg {
    pub fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub fn jittered_frame_times(hz: f64, jitter: f64, duration: f64, random_seed: u64) -> Vec<f64> {
    let mut random = Lcg(random_seed);
    let mut t = 0.0;
    let mut output = Vec::new();
    while t <= duration {
        output.push(t);
        t += (1.0 / hz) * (1.0 + jitter * (2.0 * random.next_f64() - 1.0));
    }
    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetargetClock {
    EventTimestamp,
    FrameTime,
}

pub fn frame_trace(
    token: SpringToken,
    begin: f64,
    events: &[RetargetEvent],
    frames: &[f64],
    clock: RetargetClock,
) -> Vec<f64> {
    let mut spring = Spring::at_rest(begin, token, 0.0);
    let mut waiting = events.iter().peekable();
    frames
        .iter()
        .map(|&frame| {
            while let Some(e) = waiting.next_if(|e| e.t <= frame) {
                let when = match clock {
                    RetargetClock::EventTimestamp => e.t,
                    RetargetClock::FrameTime => frame,
                };
                spring.retarget(e.target, when);
            }
            spring.eval(frame).x
        })
        .collect()
}

pub fn max_error_vs_reference(
    token: SpringToken,
    hz: f64,
    random_seed: u64,
    clock: RetargetClock,
) -> f64 {
    let events = standard_events();
    let duration = 1.2;
    let reference = reference_trace(token, 0.0, &events, 1000.0, duration + 0.01);
    let frames = jittered_frame_times(hz, 0.20, duration, random_seed);
    let sampled = frame_trace(token, 0.0, &events, &frames, clock);
    frames
        .iter()
        .zip(&sampled)
        .map(|(&frame, &x)| (x - interpolate_trace(&reference, 1000.0, frame)).abs())
        .fold(0.0, f64::max)
}

pub fn standard_events() -> [RetargetEvent; 3] {
    [
        RetargetEvent {
            t: 0.0,
            target: 400.0,
        },
        RetargetEvent {
            t: 0.080,
            target: 600.0,
        },
        RetargetEvent {
            t: 0.150,
            target: 250.0,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{
        SPRING_FOCUS, SPRING_PAGE, SPRING_SNAP, SPRING_TOGGLE, SPRINGS, SpringToken,
    };

    const RATES: [f64; 6] = [30.0, 60.0, 120.0, 144.0, 240.0, 360.0];

    #[test]
    fn every_token_stays_under_half_a_pixel_at_every_rate_with_jitter() {
        let mut worst: f64 = 0.0;
        for token in SPRINGS {
            for rate in RATES {
                for random_seed in 1..=8u64 {
                    let call_result = max_error_vs_reference(
                        token,
                        rate,
                        random_seed * 7919 + rate as u64,
                        RetargetClock::EventTimestamp,
                    );
                    assert!(
                        call_result < 0.5,
                        "{} at {rate} Hz seed {random_seed}: {call_result} px",
                        token.name
                    );
                    worst = worst.max(call_result);
                }
            }
        }
        eprintln!("spring harness worst error {worst:.6} px");
    }

    #[test]
    fn frame_time_retargeting_is_caught_by_the_harness() {
        let call_result = max_error_vs_reference(SPRING_FOCUS, 30.0, 3, RetargetClock::FrameTime);
        assert!(
            call_result > 0.5,
            "frame-time retarget should fail the harness, got {call_result}"
        );
    }

    #[test]
    fn semi_implicit_euler_is_caught_by_the_harness() {
        let events = standard_events();
        let reference = reference_trace(SPRING_TOGGLE, 0.0, &events, 1000.0, 1.21);
        let frames = jittered_frame_times(30.0, 0.2, 1.2, 11);
        let (mut x, mut v, mut target) = (0.0f64, 0.0f64, 0.0f64);
        let mut waiting = events.iter().peekable();
        let mut previous = 0.0;
        let mut worst: f64 = 0.0;
        let c = 2.0 * SPRING_TOGGLE.zeta * SPRING_TOGGLE.k.sqrt();
        for &frame in &frames {
            while let Some(e) = waiting.next_if(|e| e.t <= frame) {
                target = e.target;
            }
            let dt = frame - previous;
            previous = frame;
            v += (-SPRING_TOGGLE.k * (x - target) - c * v) * dt;
            x += v * dt;
            worst = worst.max((x - interpolate_trace(&reference, 1000.0, frame)).abs());
        }
        assert!(worst > 0.5, "euler should fail the harness, got {worst}");
    }

    fn numeric_velocity(spring: &Spring, amount: f64) -> f64 {
        let h = 1e-6;
        (spring.eval(amount + h).x - spring.eval(amount - h).x) / (2.0 * h)
    }

    #[test]
    fn velocity_is_the_exact_derivative_in_all_three_regimes() {
        let regimes = [
            SpringToken {
                name: "under",
                k: 900.0,
                zeta: 0.5,
            },
            SpringToken {
                name: "critical",
                k: 900.0,
                zeta: 1.0,
            },
            SpringToken {
                name: "over",
                k: 900.0,
                zeta: 1.7,
            },
        ];
        for token in regimes {
            let mut at_rest_result = Spring::at_rest(0.0, token, 0.0);
            at_rest_result.v0 = 350.0;
            at_rest_result.target = 400.0;
            for item in [0.01, 0.05, 0.13, 0.31, 0.7] {
                let analytic = at_rest_result.eval(item).v;
                let numeric = numeric_velocity(&at_rest_result, item);
                assert!(
                    (analytic - numeric).abs() < 1e-3 * analytic.abs().max(1.0),
                    "{}: t={item} {analytic} vs {numeric}",
                    token.name
                );
            }
        }
    }

    #[test]
    fn regimes_agree_continuously_near_critical_damping() {
        let base = |zeta| {
            let mut at_rest_result = Spring::at_rest(
                0.0,
                SpringToken {
                    name: "",
                    k: 1400.0,
                    zeta,
                },
                0.0,
            );
            at_rest_result.target = 400.0;
            at_rest_result.v0 = -120.0;
            at_rest_result.eval(0.07)
        };
        let (low, mid, high) = (base(1.0 - 1e-7), base(1.0), base(1.0 + 1e-7));
        assert!((low.x - mid.x).abs() < 1e-3 && (high.x - mid.x).abs() < 1e-3);
        assert!((low.v - mid.v).abs() < 1e-2 && (high.v - mid.v).abs() < 1e-2);
    }

    #[test]
    fn overdamped_long_gaps_stay_finite() {
        let mut at_rest_result = Spring::at_rest(
            0.0,
            SpringToken {
                name: "",
                k: 10.0,
                zeta: 40.0,
            },
            0.0,
        );
        at_rest_result.target = 400.0;
        let current_state = at_rest_result.eval(1.0e6);
        assert!(current_state.x.is_finite() && current_state.v.is_finite());
        assert!((current_state.x - 400.0).abs() < 1.0);
    }

    #[test]
    fn retarget_preserves_position_and_velocity_at_the_event_timestamp() {
        let mut at_rest_result = Spring::at_rest(0.0, SPRING_SNAP, 0.0);
        at_rest_result.retarget(400.0, 0.0);
        let earlier = at_rest_result.eval(0.08);
        at_rest_result.retarget(600.0, 0.08);
        let later = at_rest_result.eval(0.08);
        assert!((earlier.x - later.x).abs() < 1e-9);
        assert!((earlier.v - later.v).abs() < 1e-9);
    }

    #[test]
    fn focus_and_page_never_overshoot() {
        for token in [SPRING_FOCUS, SPRING_PAGE] {
            let mut at_rest_result = Spring::at_rest(0.0, token, 0.0);
            at_rest_result.retarget(400.0, 0.0);
            for index in 0..2000 {
                assert!(at_rest_result.eval(index as f64 * 0.001).x <= 400.0 + 1e-9);
            }
        }
    }

    #[test]
    fn toggle_overshoots_about_four_point_six_percent() {
        let mut at_rest_result = Spring::at_rest(0.0, SPRING_TOGGLE, 0.0);
        at_rest_result.retarget(400.0, 0.0);
        let peak = (0..1000)
            .map(|index| at_rest_result.eval(index as f64 * 0.0005).x)
            .fold(f64::MIN, f64::max);
        let overshoot = (peak - 400.0) / 400.0 * 100.0;
        assert!((overshoot - 4.6).abs() < 0.2, "{overshoot}");
    }

    #[test]
    fn settle_and_snap_rules() {
        let mut at_rest_result = Spring::at_rest(0.0, SPRING_FOCUS, 0.0);
        at_rest_result.retarget(400.0, 0.0);
        assert!(!at_rest_result.is_settled(0.05));
        assert!(at_rest_result.is_settled(0.40));
        let mut gap = at_rest_result;
        assert_eq!(gap.sample(0.05, Some(0.05 - 0.2)), 400.0);
        assert_eq!(gap.v0, 0.0);
    }
}
