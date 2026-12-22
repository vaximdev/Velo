use velo_ui::motion::Spring;
use velo_ui::theme::SpringToken;

const UNIT_SCALE: f64 = 1000.0;
const PX_SCALE: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anim {
    spring: Spring,
    token: SpringToken,
    scale: f64,
}

impl Anim {
    pub fn unit(value: f32, token: SpringToken, amount: f64) -> Self {
        Self::with_scale(value, token, amount, UNIT_SCALE)
    }

    pub fn px(value: f32, token: SpringToken, amount: f64) -> Self {
        Self::with_scale(value, token, amount, PX_SCALE)
    }

    fn with_scale(value: f32, token: SpringToken, amount: f64, factor: f64) -> Self {
        Self {
            spring: Spring::at_rest(value as f64 * factor, token, amount),
            token,
            scale: factor,
        }
    }

    pub fn set(&mut self, target: f32, amount: f64, instant: bool) {
        let goal = target as f64 * self.scale;
        if instant {
            self.spring = Spring::at_rest(goal, self.token, amount);
        } else if self.spring.target != goal {
            self.spring.retarget(goal, amount);
        }
    }

    pub fn target(&self) -> f32 {
        (self.spring.target / self.scale) as f32
    }

    pub fn settled(&self, amount: f64) -> bool {
        self.spring.is_settled(amount)
    }

    pub fn value(&self, amount: f64) -> f32 {
        if self.settled(amount) {
            return self.target();
        }
        (self.spring.eval(amount).x / self.scale) as f32
    }

    pub fn resting_at(&self, value: f32, amount: f64) -> bool {
        self.target() == value && self.settled(amount)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_ui::theme::{SPRING_SHEET, SPRING_TOAST};

    #[test]
    fn a_unit_anim_settles_exactly_on_its_target() {
        let mut unit_result = Anim::unit(0.0, SPRING_SHEET, 0.0);
        unit_result.set(1.0, 0.0, false);
        assert!(unit_result.value(0.05) > 0.0 && unit_result.value(0.05) < 1.0);
        assert!(!unit_result.settled(0.05));
        assert_eq!(unit_result.value(3.0), 1.0);
        assert!(unit_result.resting_at(1.0, 3.0));
    }

    #[test]
    fn sampling_rate_never_changes_the_curve() {
        let mut unit_result = Anim::unit(0.0, SPRING_TOAST, 0.0);
        unit_result.set(1.0, 0.0, false);
        for hz in [30.0, 60.0, 120.0, 240.0, 360.0] {
            let mut result = Anim::unit(0.0, SPRING_TOAST, 0.0);
            result.set(1.0, 0.0, false);
            let frames = (0.6 * hz) as usize;
            for index in 0..=frames {
                let t = index as f64 / hz;
                assert_eq!(
                    unit_result.value(t),
                    result.value(t),
                    "{hz} Hz frame {index}"
                );
            }
        }
    }

    #[test]
    fn retargeting_to_the_same_goal_keeps_the_motion() {
        let mut unit_result = Anim::unit(0.0, SPRING_SHEET, 0.0);
        unit_result.set(1.0, 0.0, false);
        let earlier = unit_result.value(0.1);
        unit_result.set(1.0, 0.08, false);
        assert_eq!(unit_result.value(0.1), earlier);
    }

    #[test]
    fn instant_set_jumps_and_rests() {
        let mut px_result = Anim::px(0.0, SPRING_SHEET, 0.0);
        px_result.set(300.0, 1.0, true);
        assert_eq!(px_result.value(1.0), 300.0);
        assert!(px_result.settled(1.0));
    }
}
