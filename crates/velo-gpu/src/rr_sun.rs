use crate::frame;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use velo_shader::emit::sites::sun_shadows::{self, RR_ON, USER_SUN_RR, USER_SUN_SEED};

struct Latch {
    rr_until: AtomicU64,
    upscales: AtomicU32,
}

impl Latch {
    const fn new() -> Self {
        Self {
            rr_until: AtomicU64::new(0),
            upscales: AtomicU32::new(0),
        }
    }

    fn upscaled(&self, frame: u64, by_rr: bool) {
        self.upscales.fetch_add(1, Ordering::Relaxed);
        self.rr_until.store(
            if by_rr { frame.saturating_add(2) } else { 0 },
            Ordering::Relaxed,
        );
    }

    fn word(&self, category: u32, frame: u64, enabled: bool) -> Option<u32> {
        match category {
            USER_SUN_RR => Some(
                if enabled && frame < self.rr_until.load(Ordering::Relaxed) {
                    RR_ON
                } else {
                    0
                },
            ),
            USER_SUN_SEED => Some(self.upscales.load(Ordering::Relaxed)),
            _ => None,
        }
    }
}

static LATCH: Latch = Latch::new();

pub(crate) fn upscaled(by_rr: bool) {
    LATCH.upscaled(frame::current(), by_rr);
}

pub(crate) fn word(category: u32) -> Option<u32> {
    LATCH.word(category, frame::current(), sun_shadows::settings().rr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_holds_for_the_frame_after_an_rr_upscale_only() {
        let latch = Latch::new();
        assert_eq!(latch.word(USER_SUN_RR, 0, true), Some(0));
        latch.upscaled(10, true);
        assert_eq!(latch.word(USER_SUN_RR, 10, true), Some(RR_ON));
        assert_eq!(latch.word(USER_SUN_RR, 11, true), Some(RR_ON));
        assert_eq!(latch.word(USER_SUN_RR, 12, true), Some(0));
        assert_eq!(latch.word(USER_SUN_RR, 11, false), Some(0));
        latch.upscaled(11, false);
        assert_eq!(latch.word(USER_SUN_RR, 11, true), Some(0));
    }

    #[test]
    fn the_seed_counts_upscales_and_other_kinds_are_not_ours() {
        let latch = Latch::new();
        assert_eq!(latch.word(USER_SUN_SEED, 0, true), Some(0));
        latch.upscaled(1, true);
        latch.upscaled(2, false);
        assert_eq!(latch.word(USER_SUN_SEED, 2, false), Some(2));
        assert_eq!(latch.word(velo_shader::emit::USER_ZERO, 2, true), None);
        assert_eq!(latch.word(USER_SUN_RR + 2, 2, true), None);
    }
}
