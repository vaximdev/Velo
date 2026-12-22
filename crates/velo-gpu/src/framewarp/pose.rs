use super::Input;
use super::max_degrees;
use super::parallax_enabled;
use crate::dlssfg::M4;
use crate::dlssfg::{View, perspective_lh, single};
use std::array;

type V3 = [f64; 3];
type Q = [f64; 4];

fn dot<const N: usize>(first: [f64; N], second: [f64; N]) -> f64 {
    first
        .into_iter()
        .zip(second)
        .map(|(left, right)| left * right)
        .sum()
}

fn xyz(table_row: [f64; 4]) -> V3 {
    [table_row[0], table_row[1], table_row[2]]
}

fn cross(first: V3, second: V3) -> V3 {
    [
        first[1] * second[2] - first[2] * second[1],
        first[2] * second[0] - first[0] * second[2],
        first[0] * second[1] - first[1] * second[0],
    ]
}

fn difference(first: V3, second: V3) -> V3 {
    array::from_fn(|i| first[i] - second[i])
}

fn axis_rotation(v: V3, axis: V3, angle: f64) -> V3 {
    let (s, c) = angle.sin_cos();
    let perp = cross(axis, v);
    let along = dot(axis, v) * (1.0 - c);
    array::from_fn(|i| c * v[i] + s * perp[i] + along * axis[i])
}

fn normalize(q: Q) -> Q {
    let sqrt_result = dot(q, q).sqrt();
    q.map(|item| item / sqrt_result)
}

fn quaternion(resource_view: View) -> Q {
    // Basis vectors are rows in our view; extracting a quaternion uses the
    // equivalent column-vector rotation. Flip the left-handed forward axis.
    let [x, y, z, _] = resource_view.to_world.map(xyz);
    let m = [
        [x[0], y[0], -z[0]],
        [x[1], y[1], -z[1]],
        [x[2], y[2], -z[2]],
    ];
    let trace = m[0][0] + m[1][1] + m[2][2];
    if trace > 0.0 {
        let s = (1.0 + trace).sqrt() * 2.0;
        return normalize([
            (m[2][1] - m[1][2]) / s,
            (m[0][2] - m[2][0]) / s,
            (m[1][0] - m[0][1]) / s,
            s * 0.25,
        ]);
    }
    let maximum_by_result = (0..3).max_by(|&i, &j| m[i][i].total_cmp(&m[j][j])).unwrap();
    let (j, k) = ((maximum_by_result + 1) % 3, (maximum_by_result + 2) % 3);
    let s = (1.0 + m[maximum_by_result][maximum_by_result] - m[j][j] - m[k][k]).sqrt() * 2.0;
    let mut q = [0.0; 4];
    q[maximum_by_result] = s * 0.25;
    q[j] = (m[j][maximum_by_result] + m[maximum_by_result][j]) / s;
    q[k] = (m[k][maximum_by_result] + m[maximum_by_result][k]) / s;
    q[3] = (m[k][j] - m[j][k]) / s;
    normalize(q)
}

fn slerp(first: Q, mut second: Q, amount: f64) -> Q {
    let mut cosine = dot(first, second);
    if cosine < 0.0 {
        second = second.map(|item| -item);
        cosine = -cosine;
    }
    if cosine > 0.9995 {
        return normalize(array::from_fn(|i| {
            first[i] + amount * (second[i] - first[i])
        }));
    }
    let theta = cosine.clamp(-1.0, 1.0).acos();
    let (a_weight, b_weight) = (
        ((1.0 - amount) * theta).sin() / theta.sin(),
        (amount * theta).sin() / theta.sin(),
    );
    array::from_fn(|i| first[i] * a_weight + second[i] * b_weight)
}

fn rotate(q: Q, v: V3) -> V3 {
    let axis = xyz(q);
    let uv = cross(axis, v);
    let uuv = cross(axis, uv);
    array::from_fn(|i| v[i] + 2.0 * (q[3] * uv[i] + uuv[i]))
}

fn with_basis(mut resource_view: View, basis: [V3; 3], position: V3) -> View {
    let [right, up, forward] = basis;
    resource_view.to_world = [
        [right[0], right[1], right[2], 0.0],
        [up[0], up[1], up[2], 0.0],
        [forward[0], forward[1], forward[2], 0.0],
        [position[0], position[1], position[2], 1.0],
    ];
    resource_view.from_world = [
        [right[0], up[0], forward[0], 0.0],
        [right[1], up[1], forward[1], 0.0],
        [right[2], up[2], forward[2], 0.0],
        [
            -dot(position, right),
            -dot(position, up),
            -dot(position, forward),
            1.0,
        ],
    ];
    resource_view
}

fn interpolate(this_view: View, second: View, amount: f64, inverted: bool) -> View {
    let slerp_result = slerp(quaternion(this_view), quaternion(second), amount);
    let basis =
        [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]].map(|axis| rotate(slerp_result, axis));
    let (a_position, b_position) = (xyz(this_view.to_world[3]), xyz(second.to_world[3]));
    let position = array::from_fn(|i| a_position[i] + amount * (b_position[i] - a_position[i]));
    let mut resource_view = with_basis(second, basis, position);
    let lerp = |this_amount: f32, inner_amount: f32| {
        f64::from(this_amount) + amount * (f64::from(inner_amount) - f64::from(this_amount))
    };
    let fov = lerp(this_view.fov, second.fov);
    let aspect = lerp(this_view.aspect, second.aspect);
    if let Some((p, inv, far)) = perspective_lh(
        lerp(this_view.near, second.near),
        lerp(this_view.far, second.far),
        fov,
        aspect,
        inverted,
    ) {
        (
            resource_view.to_clip,
            resource_view.from_clip,
            resource_view.far,
            resource_view.fov,
            resource_view.aspect,
        ) = (p, inv, far, fov as f32, aspect as f32);
    }
    resource_view
}

fn recenter(resource_view: View, position: V3) -> View {
    let [r, u, f, _] = resource_view.to_world.map(xyz);
    with_basis(resource_view, [r, u, f], position)
}

fn stick_deadzone([x, y]: [f64; 2]) -> [f64; 2] {
    let mag = x.hypot(y);
    if mag <= 0.20 {
        return [0.0; 2];
    }
    let factor = ((mag - 0.20) / 0.80).min(1.0) / mag;
    [x * factor, y * factor]
}

fn stick_lead(current_time: [f64; 2], tick: [f64; 2], omega: [f64; 2], elapsed: f64) -> [f64; 2] {
    let current_time = stick_deadzone(current_time);
    let tick = stick_deadzone(tick);
    if dot(current_time, tick) <= 0.0 {
        return [0.0; 2];
    }
    let ratio =
        (current_time[0].hypot(current_time[1]) / tick[0].hypot(tick[1]).max(0.10)).min(1.35);
    let gate = current_time[0].abs() > 2.5 * current_time[1].abs()
        && omega[1].abs() < 5.0_f64.to_radians();
    [
        omega[0] * ratio * elapsed,
        if gate {
            0.0
        } else {
            omega[1] * ratio * elapsed
        },
    ]
}

const MOUSE_HISTORY_CAP: usize = 16;
const MOUSE_HISTORY_WINDOW_US: u64 = 120_000;
const MOUSE_HISTORY_COALESCE_US: u64 = 7_500;

#[derive(Clone, Copy)]
struct MouseSample {
    time_us: u64,
    counts: [i32; 2],
}

#[derive(Clone, Copy)]
struct MouseHistory {
    entries: [MouseSample; MOUSE_HISTORY_CAP],
    head: usize,
    len: usize,
    epoch: u64,
}

impl Default for MouseHistory {
    fn default() -> Self {
        Self {
            entries: [MouseSample {
                time_us: 0,
                counts: [0; 2],
            }; MOUSE_HISTORY_CAP],
            head: 0,
            len: 0,
            epoch: 0,
        }
    }
}

impl MouseHistory {
    fn clear(&mut self, epoch: u64) {
        self.head = 0;
        self.len = 0;
        self.epoch = epoch;
    }

    fn at(&self, displacement: usize) -> MouseSample {
        self.entries[(self.head + displacement) % MOUSE_HISTORY_CAP]
    }

    fn set_at(&mut self, displacement: usize, sample: MouseSample) {
        let index = (self.head + displacement) % MOUSE_HISTORY_CAP;
        self.entries[index] = sample;
    }

    fn record(&mut self, epoch: u64, time_us: u64, counts: [i32; 2]) {
        if epoch == 0 || time_us == 0 {
            return;
        }
        if self.epoch != epoch {
            self.clear(epoch);
        }
        while self.len > 0 && time_us.saturating_sub(self.at(0).time_us) > MOUSE_HISTORY_WINDOW_US {
            self.head = (self.head + 1) % MOUSE_HISTORY_CAP;
            self.len -= 1;
        }
        if self.len > 0 {
            let newest = self.at(self.len - 1);
            if time_us < newest.time_us {
                return;
            }
            if time_us == newest.time_us {
                self.set_at(self.len - 1, MouseSample { time_us, counts });
                return;
            }
        }
        if self.len >= 2 {
            let previous = self.at(self.len - 2);
            if time_us.saturating_sub(previous.time_us) < MOUSE_HISTORY_COALESCE_US {
                self.set_at(self.len - 1, MouseSample { time_us, counts });
                return;
            }
        }
        if self.len == MOUSE_HISTORY_CAP {
            self.head = (self.head + 1) % MOUSE_HISTORY_CAP;
            self.len -= 1;
        }
        let slot = self.len;
        self.len += 1;
        self.set_at(slot, MouseSample { time_us, counts });
    }

    fn angular_speed(&mut self, current_time: Input, anchor: super::MouseAnchor) -> f64 {
        self.record(anchor.epoch, anchor.time_us, anchor.counts);
        self.record(
            current_time.anchor.epoch,
            current_time.time_us,
            current_time.mouse,
        );
        let rate_from = |base_us: u64, base_counts: [i32; 2]| -> f64 {
            if base_us == 0 || current_time.time_us <= base_us {
                return 0.0;
            }
            let dt_us = current_time.time_us - base_us;
            if dt_us > MOUSE_HISTORY_WINDOW_US {
                return 0.0;
            }
            let dt = (dt_us.max(4_000) as f64) / 1e6;
            let mut rad = [0.0; 2];
            for index in 0..2 {
                let mut counts =
                    f64::from(current_time.mouse[index].wrapping_sub(base_counts[index]));
                let taper = ((4.0 - counts.abs()) / 2.0).clamp(0.0, 1.0);
                if taper > 0.0 && (counts * current_time.mouse_phase[index] > 0.0 || counts == 0.0)
                {
                    counts += current_time.mouse_phase[index] * taper;
                }
                rad[index] = counts * anchor.gain[index];
            }
            rad[0].hypot(rad[1]) / dt
        };
        let mut best = rate_from(anchor.time_us, anchor.counts);
        if self.len > 0 {
            let oldest = self.at(0);
            best = best.max(rate_from(oldest.time_us, oldest.counts));
        }
        if self.len >= 2 {
            let recent = self.at(self.len - 2);
            best = best.max(rate_from(recent.time_us, recent.counts));
        }
        best
    }
}

// Pose conditioning adapted from tomk134/vodka-fw via vodka@0f331e0
// (GPL-3.0-or-later).
pub(super) struct Conditioning {
    budget: f64,
    span: f64,
    even: f64,
    correction: [f64; 2],
    last_present_us: u64,
    stepped: bool,
    mouse_history: MouseHistory,
}

impl Default for Conditioning {
    fn default() -> Self {
        Self {
            budget: 1.0,
            span: 0.0,
            even: 1.0,
            correction: [0.0; 2],
            last_present_us: 0,
            stepped: false,
            mouse_history: MouseHistory::default(),
        }
    }
}

impl Conditioning {
    pub(super) fn begin_frame(&mut self, motion: &Motion) {
        if motion.cut {
            *self = Self::default();
        } else {
            let target = (0.0167 / motion.frame_seconds()).clamp(0.45, 1.0);
            self.budget += (target - self.budget) * 0.2;
            self.stepped = false;
            // Re-anchor `self.correction` from `earlier.view` into `current.view` so
            // generated sub-frames of frame `N` never overshoot backward after `b_N`
            // advances by `view_delta`.
            let delta = motion.view_delta();
            for (previous, d) in self.correction.iter_mut().zip(delta) {
                if *previous > 0.0 && d > 0.0 {
                    *previous = (*previous - d).max(0.0);
                } else if *previous < 0.0 && d < 0.0 {
                    *previous = (*previous - d).min(0.0);
                }
            }
            let this_input = motion.earlier.input;
            let second = motion.current.input;
            if this_input.anchor.valid(this_input.time_us) {
                self.mouse_history.record(
                    this_input.anchor.epoch,
                    this_input.anchor.time_us,
                    this_input.anchor.counts,
                );
                self.mouse_history.record(
                    this_input.anchor.epoch,
                    this_input.time_us,
                    this_input.mouse,
                );
            }
            if second.anchor.valid(second.time_us) {
                self.mouse_history.record(
                    second.anchor.epoch,
                    second.anchor.time_us,
                    second.anchor.counts,
                );
                self.mouse_history
                    .record(second.anchor.epoch, second.time_us, second.mouse);
            }
        }
    }

    fn limit(&self, input: Input, fov: f32) -> f64 {
        let profile = if input.first_person {
            1.0
        } else if input.vehicle {
            0.36
        } else {
            0.68
        };
        let zoom = (f64::from(fov) / 0.95).clamp(0.45, 1.0);
        max_degrees().to_radians() * profile * self.budget * zoom
    }

    fn timing_gain(&mut self, elapsed: f64) -> f64 {
        if !(0.002 < elapsed && elapsed < 0.1) {
            return 1.0;
        }
        if self.span == 0.0 {
            self.span = elapsed;
        } else {
            self.span += (elapsed - self.span) * 0.08;
        }
        (self.span / elapsed).clamp(0.6, 1.6)
    }

    #[allow(clippy::too_many_arguments)]
    fn correct(
        &mut self,
        input: Input,
        present_us: u64,
        frame_seconds: f64,
        late_elapsed: f64,
        lead: [f64; 2],
        limit: f64,
        retained: bool,
    ) -> [f64; 2] {
        // Normalize `span` once per real `Kept` frame, while advancing `self.correction`
        // toward live `goal_k` on every present (`Generated(k)` and `Kept`) using actual
        // inter-present `dt_pres`.
        if retained && !self.stepped {
            self.stepped = true;
            self.even = self.timing_gain(late_elapsed);
        }
        let dt_pres = if self.last_present_us != 0 && present_us > self.last_present_us {
            ((present_us - self.last_present_us) as f64 / 1e6).clamp(0.0005, 0.100)
        } else {
            frame_seconds.clamp(0.0005, 0.100)
        };
        if present_us != 0 {
            self.last_present_us = present_us;
        }
        let goal = radial_limit(lead.map(|axis| axis * self.even), |angle| {
            soft_clamp(angle, limit)
        });
        let response = if input.first_person {
            0.006
        } else if input.vehicle {
            0.022
        } else {
            0.013
        };
        let alpha = 1.0 - (-dt_pres / response).exp();
        for (previous, goal) in self.correction.iter_mut().zip(goal) {
            let weight = if *previous * goal < 0.0 || goal == 0.0 {
                alpha.max(0.88)
            } else {
                alpha
            };
            *previous += (goal - *previous) * weight;
        }
        self.correction = radial_limit(self.correction, |angle| angle.min(limit));
        self.correction
    }
}

fn slow_fade(speed: f64) -> f64 {
    let clamp_result = ((speed.to_degrees() - 1.0) / 3.0).clamp(0.0, 1.0);
    clamp_result * clamp_result * (3.0 - 2.0 * clamp_result)
}

fn soft_clamp(angle: f64, limit: f64) -> f64 {
    let knee = limit * 0.75;
    if angle <= knee {
        return angle;
    }
    let excess = angle - knee;
    let span = limit - knee;
    knee + span * (excess / (excess + span))
}

fn radial_limit(turn: [f64; 2], limit: impl FnOnce(f64) -> f64) -> [f64; 2] {
    let mag = turn[0].hypot(turn[1]);
    if !mag.is_finite() || mag == 0.0 {
        return [0.0; 2];
    }
    let factor = limit(mag) / mag;
    turn.map(|axis| axis * factor)
}

#[derive(Clone, Copy)]
pub(crate) struct Stamp {
    pub view: View,
    pub input: Input,
}

#[derive(Clone, Copy)]
pub(crate) struct Motion {
    pub earlier: Stamp,
    pub current: Stamp,
    pub omega: [f64; 2],
    pub cut: bool,
}

impl Motion {
    pub fn new(earlier: Stamp, current: Stamp, filtered: &mut [f64; 2], reset: bool) -> Self {
        let this_view = earlier.view;
        let second = current.view;
        let (f0, f1) = (xyz(this_view.to_world[2]), xyz(second.to_world[2]));
        let diff = difference(xyz(second.to_world[3]), xyz(this_view.to_world[3]));
        let dt = current.input.time_us.saturating_sub(earlier.input.time_us) as f64 / 1e6;
        let cut = reset
            || !(0.001..=0.150).contains(&dt)
            || !earlier.input.gameplay
            || !current.input.gameplay
            || earlier.input.first_person != current.input.first_person
            || dot(diff, diff) > 2.5 * 2.5
            || (this_view.fov - second.fov).abs() > 3.0_f32.to_radians()
            || dot(f0, f1) < 25.0_f64.to_radians().cos();
        if cut {
            *filtered = [0.0; 2];
        } else {
            let yaw = cross(f0, f1)[2].atan2(f0[0] * f1[0] + f0[1] * f1[1]);
            let pitch = f1[2].clamp(-1.0, 1.0).asin() - f0[2].clamp(-1.0, 1.0).asin();
            let raw_value = [yaw / dt, pitch / dt];
            let speed = raw_value[0].hypot(raw_value[1]).to_degrees();
            let blend = ((speed - 15.0) / 65.0).clamp(0.0, 1.0);
            let tau = (0.180 * (1.0 - blend) + dt * blend).max(dt);
            let alpha = 1.0 - (-dt / tau).exp();
            for (filtered, raw_value) in filtered.iter_mut().zip(raw_value) {
                let deadzone = ((raw_value.abs().to_degrees() - 2.5) / 2.5).clamp(0.0, 1.0);
                *filtered += (raw_value * deadzone - *filtered) * alpha;
            }
        }
        Self {
            earlier,
            current,
            omega: *filtered,
            cut,
        }
    }

    fn frame_seconds(&self) -> f64 {
        self.current
            .input
            .time_us
            .saturating_sub(self.earlier.input.time_us) as f64
            / 1e6
    }

    fn view_delta(&self) -> [f64; 2] {
        let (f0, f1) = (
            xyz(self.earlier.view.to_world[2]),
            xyz(self.current.view.to_world[2]),
        );
        [
            cross(f0, f1)[2].atan2(f0[0] * f1[0] + f0[1] * f1[1]),
            f1[2].clamp(-1.0, 1.0).asin() - f0[2].clamp(-1.0, 1.0).asin(),
        ]
    }

    pub(super) fn predict(
        &self,
        current_time: Input,
        amount: f64,
        inverted: bool,
        output_size: [u32; 2],
        conditioning: &mut Conditioning,
        retained: bool,
    ) -> Prediction {
        let this_earlier = self.earlier;
        let this_current = self.current;
        let mut prediction = Prediction::default();
        if self.cut
            || !current_time.gameplay
            || !this_current.input.gameplay
            || current_time.first_person != this_current.input.first_person
        {
            return prediction;
        }
        let frame_seconds = self.frame_seconds();
        let interval = frame_seconds * 1e6;
        let late_us = current_time
            .time_us
            .saturating_sub(this_current.input.time_us) as f64;
        let late_elapsed = late_us / 1e6;
        if late_elapsed > 0.120 {
            return prediction;
        }
        let elapsed = (late_us + (1.0 - amount) * interval) / 1e6;
        // Validate each stamp's anchor against its own capture timestamp so
        // 30-45 FPS frames do not falsely invalidate `a`'s anchor (`#109`).
        let valid_mouse = this_earlier.input.anchor.valid(this_earlier.input.time_us)
            && this_current.input.anchor.valid(this_current.input.time_us)
            && current_time.anchor.valid(current_time.time_us)
            && this_earlier.input.anchor.epoch == this_current.input.anchor.epoch
            && this_current.input.anchor.epoch == current_time.anchor.epoch;
        let view_delta = self.view_delta();
        let mouse_moved_after_b = current_time.mouse != this_current.input.anchor.counts
            || current_time.mouse_phase != [0.0; 2];
        let mouse_recently_active =
            current_time.time_us.saturating_sub(current_time.mouse_us) <= 25_000;
        let mouse_active = valid_mouse
            && (mouse_moved_after_b
                || (this_current.input.anchor.counts != this_earlier.input.anchor.counts
                    && mouse_recently_active));
        let stale_anchor = this_current.input.anchor.time_us == this_earlier.input.anchor.time_us;
        let (mouse_bridge, mouse_lead): ([f64; 2], [f64; 2]) = if !mouse_active {
            ([0.0; 2], [0.0; 2])
        } else {
            let mut bridge = [0.0; 2];
            let mut lead = [0.0; 2];
            for index in 0..2 {
                let mut late_counts = f64::from(
                    current_time.mouse[index].wrapping_sub(this_current.input.anchor.counts[index]),
                );
                // Smooth linear taper on sub-count phase (1.0 up to 2 counts -> 0.0 at 4 counts)
                // eliminates the hard jump previously triggered at `|counts| == 3.0` (#109).
                let taper = ((4.0 - late_counts.abs()) / 2.0).clamp(0.0, 1.0);
                if taper > 0.0 && late_counts * current_time.mouse_phase[index] > 0.0 {
                    late_counts += current_time.mouse_phase[index] * taper;
                }
                let late_rad = late_counts * this_current.input.anchor.gain[index];
                if stale_anchor {
                    let target_from_a = if late_rad * view_delta[index] > 0.0
                        && late_rad.abs() < view_delta[index].abs()
                    {
                        view_delta[index]
                    } else {
                        late_rad
                    };
                    bridge[index] = (1.0 - amount) * view_delta[index];
                    lead[index] = target_from_a - view_delta[index];
                } else {
                    // Use exact camera `view_delta` for the `(1 - t)` bridge from `source(t)`
                    // to `b.view` instead of `(b.anchor - a.anchor) * gain`, removing async
                    // tick-phase sawtooth jitter on slow mouse pans (#109).
                    bridge[index] = (1.0 - amount) * view_delta[index];
                    lead[index] = late_rad;
                }
            }
            (bridge, lead)
        };
        let used_mouse = mouse_active && (mouse_bridge != [0.0; 2] || mouse_lead != [0.0; 2]);
        let (bridge, lead) = if used_mouse {
            let mouse_speed = conditioning
                .mouse_history
                .angular_speed(current_time, this_current.input.anchor);
            let fade = slow_fade(mouse_speed);
            (mouse_bridge, mouse_lead.map(|axis| axis * fade))
        } else {
            let stick = stick_lead(
                current_time.stick,
                this_current.input.stick,
                self.omega,
                late_elapsed,
            );
            if stick != [0.0; 2] {
                (
                    [
                        (1.0 - amount) * view_delta[0],
                        (1.0 - amount) * view_delta[1],
                    ],
                    stick,
                )
            } else {
                ([0.0; 2], [0.0; 2])
            }
        };
        let limit = conditioning.limit(this_current.input, this_current.view.fov);
        let [lead_yaw, lead_pitch] = conditioning.correct(
            this_current.input,
            current_time.time_us,
            frame_seconds,
            late_elapsed,
            lead,
            limit,
            retained,
        );
        let mut yaw = bridge[0] + lead_yaw;
        let mut pitch = bridge[1] + lead_pitch;
        let angle = yaw.hypot(pitch);
        let bridge_angle = bridge[0].hypot(bridge[1]);
        // Smaller lead budgets must still leave monotonically advancing headroom above the
        // rendered camera bridge across all generated sub-frames (`3x` and `4x` FG).
        let lead_headroom =
            (limit * 1.75 - bridge_angle).clamp(limit * 0.25 * amount.clamp(0.0, 1.0), limit);
        let total_limit = bridge_angle + lead_headroom;
        let angle_clamped = if bridge_angle > 0.0 && angle > total_limit {
            total_limit
        } else {
            angle
        };
        if angle > 0.0 && angle_clamped < angle {
            yaw *= angle_clamped / angle;
            pitch *= angle_clamped / angle;
        }
        let parallax = current_time.first_person && parallax_enabled();
        let mut source = interpolate(this_earlier.view, this_current.view, amount, inverted);
        let [r, u, f, position] = source.to_world.map(xyz);
        let mut target_basis = [r, u, f].map(|item| axis_rotation(item, [0.0, 0.0, 1.0], yaw));
        let pitch_axis = target_basis[0];
        target_basis = target_basis
            .map(|this_target_basis| axis_rotation(this_target_basis, pitch_axis, pitch));
        let velocity = difference(
            xyz(this_current.view.to_world[3]),
            xyz(this_earlier.view.to_world[3]),
        );
        let translation = if parallax && interval > 0.0 {
            let k = (elapsed * 1e6 / interval).min(2.0);
            let distance = dot(velocity, velocity).sqrt() * k;
            velocity.map(|this_velocity| {
                this_velocity
                    * k
                    * if distance > 0.15 {
                        0.15 / distance
                    } else {
                        1.0
                    }
            })
        } else {
            [0.0; 3]
        };
        if angle == 0.0 && !visible_translation(translation, [r, u, f], source.to_clip, output_size)
        {
            return prediction;
        }
        source = recenter(source, [0.0; 3]);
        let target = with_basis(source, target_basis, translation);
        let previous_origin = if parallax {
            difference(xyz(this_earlier.view.to_world[3]), position)
        } else {
            [0.0; 3]
        };
        let previous = recenter(this_earlier.view, previous_origin);
        prediction.matrices = [
            single(&target.clip_to_clip_of(&source)),
            single(&source.clip_to_clip_of(&target)),
            single(&target.clip_to_clip_of(&previous)),
        ];
        prediction.ngx_cameras = [
            single(&target.from_world),
            single(&target.to_clip),
            single(&source.from_world),
            single(&source.to_clip),
        ];
        prediction.active = true;
        prediction.parallax = parallax;
        prediction.degrees = angle_clamped.to_degrees();
        prediction.yaw_deg = yaw.to_degrees();
        prediction.pitch_deg = pitch.to_degrees();
        prediction.valid_mouse = valid_mouse;
        prediction.used_mouse = used_mouse;
        prediction.mouse_age_us = current_time.time_us.saturating_sub(current_time.mouse_us);
        prediction.aim_us = if used_mouse {
            prediction.mouse_age_us
        } else {
            current_time.stick_age_us
        };
        prediction
    }
}

// The 0.75 m depth mask excludes nearer view-model pixels. At that
// boundary, use the maximum projected translation over the screen corners.
fn visible_translation(translation: V3, basis: [V3; 3], clip: M4, size: [u32; 2]) -> bool {
    let [x, y, z] = basis.map(|axis| dot(axis, translation));
    let depth = 0.75 - z;
    let dx = (clip[0][0] * x).abs() + z.abs();
    let dy = (clip[1][1] * y).abs() + z.abs();
    (dx * f64::from(size[0])).hypot(dy * f64::from(size[1])) >= depth
}

#[cfg(test)]
#[test]
fn translation_only_requires_at_least_half_an_output_pixel_at_the_nearest_world_depth() {
    let basis = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let clip = IDENTITY.map(|table_row| table_row.map(f64::from));
    let size = [1920, 1080];
    let half_pixel_sideways = 0.75 / f64::from(size[0]);
    assert!(!visible_translation([0.0; 3], basis, clip, size));
    assert!(!visible_translation(
        [0.99 * half_pixel_sideways, 0.0, 0.0],
        basis,
        clip,
        size
    ));
    assert!(visible_translation(
        [1.01 * half_pixel_sideways, 0.0, 0.0],
        basis,
        clip,
        size
    ));
    assert!(!visible_translation([0.0, 0.0, 0.0001], basis, clip, size));
    assert!(visible_translation([0.0, 0.0, 0.002], basis, clip, size));
}

pub(super) type Matrices = [[[f32; 4]; 4]; 3];
pub(super) type NgxCameras = [[[f32; 4]; 4]; 4];
pub(super) const IDENTITY: [[f32; 4]; 4] = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

pub(super) struct Prediction {
    pub matrices: Matrices,
    pub ngx_cameras: NgxCameras,
    pub active: bool,
    pub parallax: bool,
    pub degrees: f64,
    pub yaw_deg: f64,
    pub pitch_deg: f64,
    pub valid_mouse: bool,
    pub used_mouse: bool,
    pub mouse_age_us: u64,
    pub aim_us: u64,
}

impl Default for Prediction {
    fn default() -> Self {
        Self {
            matrices: [IDENTITY; 3],
            ngx_cameras: [IDENTITY; 4],
            active: false,
            parallax: false,
            degrees: 0.0,
            yaw_deg: 0.0,
            pitch_deg: 0.0,
            valid_mouse: false,
            used_mouse: false,
            mouse_age_us: 0,
            aim_us: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_turn_fade_is_zero_below_one_degree_per_second() {
        for speed in [0.0_f64, 0.99, 1.0] {
            assert_eq!(slow_fade(speed.to_radians()), 0.0);
        }
        assert!((slow_fade(2.5_f64.to_radians()) - 0.5).abs() < 1e-12);
        assert_eq!(slow_fade(5.0_f64.to_radians()), 1.0);
    }

    fn motion_at_10ms() -> Motion {
        let earlier = Stamp {
            view: yaw_view(0.0),
            input: Input::default(),
        };
        let current = Stamp {
            input: Input {
                time_us: 10_000,
                ..earlier.input
            },
            ..earlier
        };
        Motion {
            earlier,
            current,
            omega: [0.0; 2],
            cut: false,
        }
    }

    #[test]
    fn reach_scales_with_camera_profile_frame_budget_and_zoom() {
        let mut current_state = Conditioning::default();
        let on_foot = Input::default();
        let vehicle = Input {
            vehicle: true,
            ..on_foot
        };
        let first = Input {
            first_person: true,
            ..vehicle
        };
        let full = super::super::max_degrees().to_radians();
        assert!((current_state.limit(first, 1.0) - full).abs() < 1e-12);
        assert!((current_state.limit(on_foot, 1.0) - full * 0.68).abs() < 1e-12);
        assert!((current_state.limit(vehicle, 1.0) - full * 0.36).abs() < 1e-12);

        let mut motion = motion_at_10ms();
        motion.current.input.time_us = 50_000;
        current_state.begin_frame(&motion);
        assert!((current_state.budget - 0.89).abs() < 1e-12);
        assert!((current_state.limit(on_foot, 0.475) - full * 0.68 * 0.89 * 0.5).abs() < 1e-8);
        assert!((current_state.limit(first, 0.1) - full * 0.89 * 0.45).abs() < 1e-12);
    }

    #[test]
    fn correction_advances_every_present_normalizes_span_once_on_kept_and_resets_on_cut() {
        let mut current_state = Conditioning::default();
        let mut motion = motion_at_10ms();
        let input = motion.current.input;
        current_state.begin_frame(&motion);

        // Generated sub-frames advance smoothly per present using `dt_pres`, without touching `span`.
        let g0 = current_state.correct(input, 15_000, 0.010, 0.005, [0.010, 0.0], 0.1, false);
        let alpha_initial = 1.0 - (-0.010_f64 / 0.013).exp();
        assert!((g0[0] - 0.010 * alpha_initial).abs() < 1e-12);
        assert_eq!(current_state.span, 0.0);

        let g1 = current_state.correct(input, 20_000, 0.010, 0.010, [0.015, 0.0], 0.1, false);
        let alpha_5ms = 1.0 - (-0.005_f64 / 0.013).exp();
        assert!((g1[0] - (g0[0] + (0.015 - g0[0]) * alpha_5ms)).abs() < 1e-12);
        assert!(
            g1[0] > g0[0],
            "generated sub-frame 1 must advance past sub-frame 0"
        );
        assert_eq!(current_state.span, 0.0);

        // `kept = true` normalizes `span` once per real frame and advances `correction`.
        let retained = current_state.correct(input, 25_000, 0.010, 0.020, [0.020, 0.0], 0.1, true);
        assert!(retained[0] > g1[0]);
        assert_eq!(current_state.span, 0.020);
        // Duplicate `kept = true` in the same frame does not re-normalize `span`.
        let _ = current_state.correct(input, 30_000, 0.010, 0.080, [0.020, 0.0], 0.1, true);
        assert_eq!(current_state.span, 0.020);

        // Reversal and stop both fast-decay with weight `>= 0.88`.
        current_state.begin_frame(&motion);
        let previous = current_state.correction[0];
        let reversed = current_state.correct(input, 35_000, 0.010, 0.020, [-0.01, 0.0], 0.1, true);
        assert!((reversed[0] - (0.12 * previous - 0.88 * 0.01)).abs() < 1e-12);

        current_state.begin_frame(&motion);
        let released = current_state.correct(input, 40_000, 0.010, 0.020, [0.0; 2], 0.1, true);
        assert!((released[0] - 0.12 * reversed[0]).abs() < 1e-12);

        motion.cut = true;
        current_state.begin_frame(&motion);
        assert_eq!(current_state.correction, [0.0; 2]);
        assert_eq!(current_state.span, 0.0);
        assert_eq!(current_state.even, 1.0);
        assert_eq!(current_state.last_present_us, 0);
        assert_eq!(current_state.budget, 1.0);
    }

    #[test]
    fn timing_normalization_eases_and_clamps_the_kept_span() {
        let mut current_state = Conditioning::default();
        assert_eq!(current_state.timing_gain(0.020), 1.0);
        assert_eq!(current_state.timing_gain(0.010), 1.6);
        assert!((current_state.span - 0.0192).abs() < 1e-12);
        assert_eq!(current_state.timing_gain(0.090), 0.6);
        let span = current_state.span;
        assert_eq!(current_state.timing_gain(0.002), 1.0);
        assert_eq!(current_state.timing_gain(0.100), 1.0);
        assert_eq!(current_state.span, span);
    }

    #[test]
    fn soft_knee_is_linear_through_75_percent_and_bounded() {
        for angle in [0.0, 0.25, 0.75] {
            assert_eq!(soft_clamp(angle, 1.0), angle);
        }
        assert!((0.75..0.9).contains(&soft_clamp(0.9, 1.0)));
        assert!(soft_clamp(1000.0, 1.0) <= 1.0);
    }

    #[test]
    fn controller_pitch_noise_and_release_have_zero_overshoot() {
        let omega = [0.4, 4.0_f64.to_radians()];
        let stick = [0.80, 0.1];
        let pan = stick_lead(stick, stick, omega, 0.02);
        assert!(pan[0] > 0.0);
        assert_eq!(pan[1], 0.0);
        assert_eq!(stick_lead([0.0; 2], stick, omega, 0.02), [0.0; 2]);
        assert_eq!(stick_lead([-0.8, -0.1], stick, omega, 0.02), [0.0; 2]);
    }

    #[test]
    fn subframe_slerp_moves_monotonically_on_the_short_arc() {
        let i = [1.0, 0.0, 0.0];
        let angle = 2.8_f64;
        let b = [0.0, 0.0, (angle / 2.0).sin(), (angle / 2.0).cos()];
        for total in 2..=6 {
            let mut previous = 0.0;
            for index in 1..=total {
                let t = f64::from(index) / f64::from(total);
                let [x, y, _] = rotate(slerp([0.0, 0.0, 0.0, 1.0], b, t), i);
                let yaw = y.atan2(x);
                assert!(yaw > previous);
                assert!((yaw - angle * t).abs() < 1e-12);
                previous = yaw;
            }
        }
    }

    fn yaw_view(yaw: f64) -> View {
        let (s, c) = yaw.sin_cos();
        let right = [c, s, 0.0];
        let forward = [-s, c, 0.0];
        let up = [0.0, 0.0, 1.0];
        let (to_clip, from_clip, far) =
            perspective_lh(0.1, 1000.0, 60.0_f64.to_radians(), 16.0 / 9.0, true).unwrap();
        let resource_view = View {
            to_world: [[0.0; 4]; 4],
            from_world: [[0.0; 4]; 4],
            to_clip,
            from_clip,
            near: 0.1,
            far,
            fov: 60.0_f32.to_radians(),
            aspect: 16.0 / 9.0,
            synced: false,
        };
        with_basis(resource_view, [right, up, forward], [0.0; 3])
    }

    #[test]
    fn slow_mouse_pan_stays_monotonic_across_subframes_and_30fps_anchor_age() {
        use crate::framewarp::MouseAnchor;
        let gain = [0.002, 0.002];
        let a_anchor = MouseAnchor {
            counts: [100, 0],
            gain,
            time_us: 25_000,
            epoch: 1,
        };
        let b_anchor = MouseAnchor {
            counts: [101, 0],
            gain,
            time_us: 120_000,
            epoch: 1,
        };
        let timestamp = Stamp {
            view: yaw_view(0.0),
            input: Input {
                mouse: [100, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: 99_000,
                anchor: a_anchor,
                stick: [0.0, 0.0],
                stick_age_us: 0,
                time_us: 100_000,
                gameplay: true,
                first_person: false,
                vehicle: false,
            },
        };
        let this_stamp = Stamp {
            view: yaw_view(0.006),
            input: Input {
                mouse: [101, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: 132_000,
                anchor: b_anchor,
                stick: [0.0, 0.0],
                stick_age_us: 0,
                time_us: 133_000,
                gameplay: true,
                first_person: false,
                vehicle: false,
            },
        };
        let mut omega = [0.0; 2];
        let motion = Motion::new(timestamp, this_stamp, &mut omega, false);
        let mut conditioning = Conditioning::default();
        conditioning.begin_frame(&motion);

        let mut previous_total = 0.0;
        for step in 1i32..=3 {
            let t = f64::from(step) / 3.0;
            let current_time = Input {
                mouse: [101 + step, 0],
                mouse_phase: [0.3, 0.0],
                mouse_us: 133_000 + (step as u64) * 10_000,
                anchor: b_anchor,
                stick: [0.0, 0.0],
                stick_age_us: 0,
                time_us: 133_000 + (step as u64) * 11_000,
                gameplay: true,
                first_person: false,
                vehicle: false,
            };
            let predicate = motion.predict(
                current_time,
                t,
                true,
                [2560, 1440],
                &mut conditioning,
                t == 1.0,
            );
            assert!(predicate.active && predicate.valid_mouse && predicate.used_mouse);
            let total_yaw = t * 0.006 + predicate.yaw_deg.to_radians();
            assert!(
                total_yaw > previous_total,
                "step {step}: non-strictly-monotonic yaw {total_yaw} <= {previous_total}"
            );
            previous_total = total_yaw;
        }
    }

    #[test]
    fn thirty_fps_fg_pan_stays_monotonic_under_high_latency_for_mouse_and_stick() {
        use crate::framewarp::MouseAnchor;
        let gain = [0.002, 0.002];
        let view_step = 4.0_f64.to_radians();
        let a_anchor = MouseAnchor {
            counts: [100, 0],
            gain,
            time_us: 90_000,
            epoch: 1,
        };
        let b_anchor = MouseAnchor {
            counts: [135, 0],
            gain,
            time_us: 123_000,
            epoch: 1,
        };
        let timestamp = Stamp {
            view: yaw_view(0.0),
            input: Input {
                mouse: [100, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: 99_000,
                anchor: a_anchor,
                stick: [0.85, 0.0],
                stick_age_us: 2_000,
                time_us: 100_000,
                gameplay: true,
                first_person: false,
                vehicle: false,
            },
        };
        let this_stamp = Stamp {
            view: yaw_view(view_step),
            input: Input {
                mouse: [135, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: 132_000,
                anchor: b_anchor,
                stick: [0.85, 0.0],
                stick_age_us: 2_000,
                time_us: 133_333,
                gameplay: true,
                first_person: false,
                vehicle: false,
            },
        };
        let mut omega = [0.0; 2];
        let motion = Motion::new(timestamp, this_stamp, &mut omega, false);
        let mut conditioning = Conditioning::default();
        conditioning.begin_frame(&motion);

        let mut previous_mouse = 0.0;
        for (index, t) in [0.5_f64, 1.0].into_iter().enumerate() {
            let now_t = 218_000 + (index as u64) * 16_000;
            let now_anchor = MouseAnchor {
                counts: [145 + (index as i32) * 15, 0],
                gain,
                time_us: now_t - 10_000,
                epoch: 1,
            };
            let current_time = Input {
                mouse: [145 + (index as i32) * 15, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: now_t - 3_000,
                anchor: now_anchor,
                stick: [0.0, 0.0],
                stick_age_us: 0,
                time_us: now_t,
                gameplay: true,
                first_person: false,
                vehicle: false,
            };
            let predicate = motion.predict(
                current_time,
                t,
                true,
                [2560, 1440],
                &mut conditioning,
                t == 1.0,
            );
            assert!(
                predicate.active && predicate.used_mouse,
                "t={t} must stay active at 85ms 30fps FG"
            );
            let displayed = t * view_step + predicate.yaw_deg.to_radians();
            assert!(
                displayed > previous_mouse && displayed + 1e-12 >= view_step,
                "t={t}: displayed={displayed} prev={previous_mouse} view_step={view_step}"
            );
            previous_mouse = displayed;
        }

        let mut conditioning = Conditioning::default();
        conditioning.begin_frame(&motion);
        let mut previous_stick = 0.0;
        for step in 1_u32..=3 {
            let t = f64::from(step) / 3.0;
            let current_time = Input {
                mouse: [0, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: 0,
                anchor: MouseAnchor::default(),
                stick: [0.85, 0.0],
                stick_age_us: 1_500,
                time_us: 150_000 + u64::from(step) * 11_000,
                gameplay: true,
                first_person: false,
                vehicle: false,
            };
            let predicate = motion.predict(
                current_time,
                t,
                true,
                [2560, 1440],
                &mut conditioning,
                t == 1.0,
            );
            assert!(
                predicate.active && !predicate.used_mouse,
                "stick step {step} must stay active"
            );
            let displayed = t * view_step + predicate.yaw_deg.to_radians();
            assert!(
                displayed > previous_stick,
                "stick step {step}: non-strictly-monotonic displayed={displayed} <= prev={previous_stick}"
            );
            previous_stick = displayed;
        }
    }

    #[test]
    fn stopped_mouse_does_not_snap_generated_frame_to_kept() {
        use crate::framewarp::MouseAnchor;
        let gain = [0.002, 0.002];
        let a_anchor = MouseAnchor {
            counts: [100, 0],
            gain,
            time_us: 90_000,
            epoch: 1,
        };
        let b_anchor = MouseAnchor {
            counts: [110, 0],
            gain,
            time_us: 120_000,
            epoch: 1,
        };
        let timestamp = Stamp {
            view: yaw_view(0.0),
            input: Input {
                mouse: [100, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: 95_000,
                anchor: a_anchor,
                stick: [0.0, 0.0],
                stick_age_us: 0,
                time_us: 100_000,
                gameplay: true,
                first_person: false,
                vehicle: false,
            },
        };
        let this_stamp = Stamp {
            view: yaw_view(0.02),
            input: Input {
                mouse: [110, 0],
                mouse_phase: [0.0, 0.0],
                mouse_us: 120_000,
                anchor: b_anchor,
                stick: [0.0, 0.0],
                stick_age_us: 0,
                time_us: 133_000,
                gameplay: true,
                first_person: false,
                vehicle: false,
            },
        };
        let mut omega = [0.0; 2];
        let motion = Motion::new(timestamp, this_stamp, &mut omega, false);
        let mut conditioning = Conditioning::default();
        conditioning.begin_frame(&motion);
        let current_time = Input {
            mouse: [110, 0],
            mouse_phase: [0.0, 0.0],
            mouse_us: 120_000,
            anchor: b_anchor,
            stick: [0.0, 0.0],
            stick_age_us: 0,
            time_us: 165_000,
            gameplay: true,
            first_person: false,
            vehicle: false,
        };
        let predicate = motion.predict(
            current_time,
            0.5,
            true,
            [2560, 1440],
            &mut conditioning,
            false,
        );
        assert!(
            !predicate.active,
            "idle mouse >25ms should not snap generated frame forward"
        );
    }

    #[test]
    fn constant_velocity_pan_is_strictly_monotonic_across_three_frames_at_3x_and_4x_fg() {
        use crate::framewarp::MouseAnchor;
        let gain = [0.002, 0.002];
        let frame_us = 33_333_u64;
        // 36 counts/frame * 0.002 rad/count = 0.072 rad/frame (~4.125 deg/frame, ~124 deg/s)
        // and 12 counts/frame * 0.002 rad/count = 0.024 rad/frame (~1.375 deg/frame, ~41 deg/s).
        for counts_per_frame in [12_i32, 36_i32] {
            let view_step = f64::from(counts_per_frame) * gain[0];
            for fg_mult in [3_u32, 4_u32] {
                let pres_us = frame_us / u64::from(fg_mult);

                // --- Mouse 3-real-frame (`9` and `12` sub-frame) constant-velocity pan ---
                let mut omega = [0.0; 2];
                let mut conditioning = Conditioning::default();
                let mut previous_mouse = 0.0_f64;
                let mut total_mouse_subframes = 0_u32;
                for frame in 0_u32..3 {
                    let t_a = 100_000 + u64::from(frame) * frame_us;
                    let t_b = t_a + frame_us;
                    let c_a = 100 + (frame as i32) * counts_per_frame;
                    let c_b = c_a + counts_per_frame;
                    let a_yaw = f64::from(frame) * view_step;
                    let b_yaw = a_yaw + view_step;
                    let a_anchor = MouseAnchor {
                        counts: [c_a, 0],
                        gain,
                        time_us: t_a - 2_000,
                        epoch: 1,
                    };
                    let b_anchor = MouseAnchor {
                        counts: [c_b, 0],
                        gain,
                        time_us: t_b - 2_000,
                        epoch: 1,
                    };
                    let timestamp = Stamp {
                        view: yaw_view(a_yaw),
                        input: Input {
                            mouse: [c_a, 0],
                            mouse_us: t_a - 1_000,
                            anchor: a_anchor,
                            time_us: t_a,
                            gameplay: true,
                            ..Input::default()
                        },
                    };
                    let this_stamp = Stamp {
                        view: yaw_view(b_yaw),
                        input: Input {
                            mouse: [c_b, 0],
                            mouse_us: t_b - 1_000,
                            anchor: b_anchor,
                            time_us: t_b,
                            gameplay: true,
                            ..Input::default()
                        },
                    };
                    let motion = Motion::new(timestamp, this_stamp, &mut omega, false);
                    conditioning.begin_frame(&motion);
                    for step in 1..=fg_mult {
                        let t = f64::from(step) / f64::from(fg_mult);
                        let retained = step == fg_mult;
                        let now_us = t_b + 12_000 + u64::from(step) * pres_us;
                        let late_s = (now_us - b_anchor.time_us) as f64 / 1e6;
                        let exact_counts =
                            (late_s / (frame_us as f64 / 1e6)) * f64::from(counts_per_frame);
                        let entire = exact_counts.floor() as i32;
                        let frac = exact_counts - f64::from(entire);
                        let current_time = Input {
                            mouse: [c_b + entire, 0],
                            mouse_phase: [frac, 0.0],
                            mouse_us: now_us - 500,
                            anchor: b_anchor,
                            time_us: now_us,
                            gameplay: true,
                            ..Input::default()
                        };
                        let predicate = motion.predict(
                            current_time,
                            t,
                            true,
                            [2560, 1440],
                            &mut conditioning,
                            retained,
                        );
                        assert!(
                            predicate.active && predicate.used_mouse,
                            "mouse {fg_mult}x frame={frame} step={step} must be active"
                        );
                        let displayed = a_yaw + t * view_step + predicate.yaw_deg.to_radians();
                        assert!(
                            displayed > previous_mouse,
                            "mouse {fg_mult}x counts={counts_per_frame} frame={frame} step={step}: displayed={displayed} <= prev_mouse={previous_mouse}"
                        );
                        previous_mouse = displayed;
                        total_mouse_subframes += 1;
                    }
                }
                assert_eq!(total_mouse_subframes, 3 * fg_mult);

                // --- Stick 3-real-frame (`9` and `12` sub-frame) constant-velocity pan ---
                let mut stick_omega = [0.0; 2];
                let mut stick_condition = Conditioning::default();
                let mut previous_stick = 0.0_f64;
                let mut total_stick_subframes = 0_u32;
                for frame in 0_u32..3 {
                    let t_a = 100_000 + u64::from(frame) * frame_us;
                    let t_b = t_a + frame_us;
                    let a_yaw = f64::from(frame) * view_step;
                    let b_yaw = a_yaw + view_step;
                    let timestamp = Stamp {
                        view: yaw_view(a_yaw),
                        input: Input {
                            stick: [0.85, 0.0],
                            stick_age_us: 1_500,
                            time_us: t_a,
                            gameplay: true,
                            ..Input::default()
                        },
                    };
                    let this_stamp = Stamp {
                        view: yaw_view(b_yaw),
                        input: Input {
                            stick: [0.85, 0.0],
                            stick_age_us: 1_500,
                            time_us: t_b,
                            gameplay: true,
                            ..Input::default()
                        },
                    };
                    let motion = Motion::new(timestamp, this_stamp, &mut stick_omega, false);
                    stick_condition.begin_frame(&motion);
                    for step in 1..=fg_mult {
                        let t = f64::from(step) / f64::from(fg_mult);
                        let retained = step == fg_mult;
                        let now_us = t_b + 12_000 + u64::from(step) * pres_us;
                        let current_time = Input {
                            stick: [0.85, 0.0],
                            stick_age_us: 1_500,
                            time_us: now_us,
                            gameplay: true,
                            ..Input::default()
                        };
                        let predicate = motion.predict(
                            current_time,
                            t,
                            true,
                            [2560, 1440],
                            &mut stick_condition,
                            retained,
                        );
                        assert!(
                            predicate.active && !predicate.used_mouse,
                            "stick {fg_mult}x frame={frame} step={step} must be active"
                        );
                        let displayed = a_yaw + t * view_step + predicate.yaw_deg.to_radians();
                        assert!(
                            displayed > previous_stick,
                            "stick {fg_mult}x counts={counts_per_frame} frame={frame} step={step}: displayed={displayed} <= prev_stick={previous_stick}"
                        );
                        previous_stick = displayed;
                        total_stick_subframes += 1;
                    }
                }
                assert_eq!(total_stick_subframes, 3 * fg_mult);
            }
        }
    }

    #[test]
    fn mouse_history_ring_responds_immediately_on_turn_onset_without_deadzone_lag() {
        use crate::framewarp::MouseAnchor;
        let gain = [0.002, 0.002];
        // Both rendered camera stamps are stationary (`yaw == 0.0`), so `motion.omega == [0.0, 0.0]`.
        let a_anchor = MouseAnchor {
            counts: [100, 0],
            gain,
            time_us: 100_000,
            epoch: 1,
        };
        let b_anchor = MouseAnchor {
            counts: [100, 0],
            gain,
            time_us: 116_000,
            epoch: 1,
        };
        let timestamp = Stamp {
            view: yaw_view(0.0),
            input: Input {
                mouse: [100, 0],
                mouse_us: 100_000,
                anchor: a_anchor,
                time_us: 100_000,
                gameplay: true,
                ..Input::default()
            },
        };
        let this_stamp = Stamp {
            view: yaw_view(0.0),
            input: Input {
                mouse: [100, 0],
                mouse_us: 116_000,
                anchor: b_anchor,
                time_us: 116_667,
                gameplay: true,
                ..Input::default()
            },
        };
        let mut omega = [0.0; 2];
        let motion = Motion::new(timestamp, this_stamp, &mut omega, false);
        assert_eq!(
            motion.omega,
            [0.0, 0.0],
            "camera omega has not moved yet on turn onset"
        );
        let mut conditioning = Conditioning::default();
        conditioning.begin_frame(&motion);
        // 5 ms after `b`, user starts turning (+4 counts = 0.46 deg over ~5.7 ms).
        let current_time = Input {
            mouse: [104, 0],
            mouse_us: 121_000,
            anchor: b_anchor,
            time_us: 121_667,
            gameplay: true,
            ..Input::default()
        };
        let predicate = motion.predict(
            current_time,
            0.5,
            true,
            [2560, 1440],
            &mut conditioning,
            false,
        );
        assert!(
            predicate.active && predicate.used_mouse,
            "turn onset must warp immediately on sub-frame 0"
        );
        assert!(
            predicate.yaw_deg > 0.1,
            "expected positive immediate yaw warp, got {}",
            predicate.yaw_deg
        );
    }

    #[test]
    fn first_person_defaults_to_pure_eye_rotation_without_parallax() {
        use crate::framewarp::MouseAnchor;
        let gain = [0.002, 0.002];
        let a_anchor = MouseAnchor {
            counts: [100, 0],
            gain,
            time_us: 100_000,
            epoch: 1,
        };
        let b_anchor = MouseAnchor {
            counts: [108, 0],
            gain,
            time_us: 116_000,
            epoch: 1,
        };
        let mut b_view = yaw_view(0.016);
        b_view.to_world[3] = [0.25, 0.0, 0.0, 1.0];
        let timestamp = Stamp {
            view: yaw_view(0.0),
            input: Input {
                mouse: [100, 0],
                mouse_us: 100_000,
                anchor: a_anchor,
                time_us: 100_000,
                gameplay: true,
                first_person: true,
                ..Input::default()
            },
        };
        let this_stamp = Stamp {
            view: b_view,
            input: Input {
                mouse: [108, 0],
                mouse_us: 116_000,
                anchor: b_anchor,
                time_us: 116_667,
                gameplay: true,
                first_person: true,
                ..Input::default()
            },
        };
        let mut omega = [0.0; 2];
        let motion = Motion::new(timestamp, this_stamp, &mut omega, false);
        let mut conditioning = Conditioning::default();
        conditioning.begin_frame(&motion);
        let current_time = Input {
            mouse: [114, 0],
            mouse_us: 121_000,
            anchor: b_anchor,
            time_us: 122_000,
            gameplay: true,
            first_person: true,
            ..Input::default()
        };
        let predicate = motion.predict(
            current_time,
            1.0,
            true,
            [2560, 1440],
            &mut conditioning,
            true,
        );
        assert!(predicate.active);
        assert!(
            !predicate.parallax,
            "1st-person must default to pure eye-rotation (!parallax) unless VELO_FRAME_WARP_PARALLAX=1"
        );
        assert_ne!(predicate.ngx_cameras[0], predicate.ngx_cameras[2]);
    }
}
