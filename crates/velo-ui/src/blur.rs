use crate::primitives::{GlassRegion, MAX_GLASS};

pub const LEVELS: usize = 3;
pub const ROI_MARGIN_TEXELS: i32 = 2;
pub const MIN_GLASS_OUTPUT: u32 = 64;
pub const DESIGN_WIDTH: f32 = 1920.0;
pub const DESIGN_HEIGHT: f32 = 1080.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlurPlan {
    pub offset: f32,
    counts: [usize; LEVELS],
    rois: [[[i32; 4]; MAX_GLASS]; LEVELS],
    frame_count: usize,
    frame: [[i32; 4]; MAX_GLASS],
}

impl Default for BlurPlan {
    fn default() -> Self {
        Self {
            offset: 0.0,
            counts: [0; LEVELS],
            rois: [[[0; 4]; MAX_GLASS]; LEVELS],
            frame_count: 0,
            frame: [[0; 4]; MAX_GLASS],
        }
    }
}

pub fn level_sizes(width: u32, height: u32) -> [LevelSize; LEVELS] {
    let half = LevelSize {
        width: width.div_ceil(2),
        height: height.div_ceil(2),
    };
    let quarter = LevelSize {
        width: width.div_ceil(4),
        height: height.div_ceil(4),
    };
    [half, quarter, half]
}

pub fn ui_scale(width: u32, height: u32) -> f32 {
    (width as f32 / DESIGN_WIDTH).min(height as f32 / DESIGN_HEIGHT)
}

pub fn final_reach(displacement: f32) -> f32 {
    displacement
}

pub fn up_reach(displacement: f32) -> f32 {
    displacement
}

pub fn down_reach(displacement: f32) -> f32 {
    0.5 * displacement
}

fn need_axis(low: i32, high: i32, target: u32, source: u32, reach: f32) -> (i32, i32) {
    let k = source as f64 / target as f64;
    let reach = reach as f64;
    let minimum = (low as f64 + 0.5) * k - reach;
    let maximum = (high as f64 - 0.5) * k + reach;
    let first = (minimum - 0.5).floor() as i32 - ROI_MARGIN_TEXELS;
    let second = (maximum - 0.5).floor() as i32 + 2 + ROI_MARGIN_TEXELS;
    (first.max(0), second.min(source as i32))
}

pub fn source_footprint(
    target_rect: [i32; 4],
    target: LevelSize,
    source: LevelSize,
    reach: f32,
) -> [i32; 4] {
    let (x0, x1) = need_axis(
        target_rect[0],
        target_rect[2],
        target.width,
        source.width,
        reach,
    );
    let (y0, y1) = need_axis(
        target_rect[1],
        target_rect[3],
        target.height,
        source.height,
        reach,
    );
    [x0, y0, x1, y1]
}

fn overlaps(first: &[i32; 4], second: &[i32; 4]) -> bool {
    first[0] < second[2] && second[0] < first[2] && first[1] < second[3] && second[1] < first[3]
}

fn merge(rects: &mut [[i32; 4]; MAX_GLASS], mut number: usize) -> usize {
    let mut modified = true;
    while modified {
        modified = false;
        let mut i = 0;
        while i < number {
            let mut j = i + 1;
            while j < number {
                if overlaps(&rects[i], &rects[j]) {
                    let area = rects[j];
                    let this_rect = &mut rects[i];
                    *this_rect = [
                        this_rect[0].min(area[0]),
                        this_rect[1].min(area[1]),
                        this_rect[2].max(area[2]),
                        this_rect[3].max(area[3]),
                    ];
                    rects[j] = rects[number - 1];
                    number -= 1;
                    modified = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }
    number
}

impl BlurPlan {
    pub fn new(regions: &[GlassRegion], slot_mask: u32, width: u32, height: u32) -> Self {
        let mut chosen_plan = Self::default();
        chosen_plan.rebuild(regions, slot_mask, width, height);
        chosen_plan
    }

    pub fn rebuild(&mut self, regions: &[GlassRegion], slot_mask: u32, width: u32, height: u32) {
        *self = Self::default();
        if width < MIN_GLASS_OUTPUT || height < MIN_GLASS_OUTPUT {
            return;
        }
        let full = LevelSize { width, height };
        let sizes = level_sizes(width, height);
        self.offset = ui_scale(width, height);
        let mut n = 0;
        for region in regions
            .iter()
            .filter(|region| region.slot & slot_mask != 0)
            .take(MAX_GLASS)
        {
            let this_rect = region.rect;
            if this_rect[2] <= this_rect[0] || this_rect[3] <= this_rect[1] {
                continue;
            }
            self.rois[2][n] = source_footprint(this_rect, full, sizes[2], final_reach(self.offset));
            n += 1;
        }
        self.counts[2] = merge(&mut self.rois[2], n);
        for (target_level, source_level, reach) in [
            (2usize, 1usize, up_reach(self.offset)),
            (1, 0, down_reach(self.offset)),
        ] {
            let total = self.counts[target_level];
            for index in 0..total {
                self.rois[source_level][index] = source_footprint(
                    self.rois[target_level][index],
                    sizes[target_level],
                    sizes[source_level],
                    reach,
                );
            }
            self.counts[source_level] = merge(&mut self.rois[source_level], total);
        }
        for index in 0..self.counts[0] {
            self.frame[index] =
                source_footprint(self.rois[0][index], sizes[0], full, down_reach(self.offset));
        }
        self.frame_count = merge(&mut self.frame, self.counts[0]);
    }

    pub fn is_empty(&self) -> bool {
        self.counts[0] == 0
    }

    pub fn rois(&self, level: usize) -> &[[i32; 4]] {
        &self.rois[level][..self.counts[level]]
    }

    pub fn frame_rects(&self) -> &[[i32; 4]] {
        &self.frame[..self.frame_count]
    }

    pub fn max_extent(&self, level: usize) -> (u32, u32) {
        self.rois(level).iter().fold((0, 0), |(w, h), r| {
            (w.max((r[2] - r[0]) as u32), h.max((r[3] - r[1]) as u32))
        })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn shrink_for_test(&mut self, texels: i32) {
        for index in 0..LEVELS {
            for item in &mut self.rois[index][..self.counts[index]] {
                *item = [
                    item[0] + texels,
                    item[1] + texels,
                    (item[2] - texels).max(item[0] + texels),
                    (item[3] - texels).max(item[1] + texels),
                ];
            }
        }
    }

    pub fn blurred_pixels(&self) -> u64 {
        (0..LEVELS)
            .flat_map(|index| self.rois(index))
            .map(|item| ((item[2] - item[0]) as u64) * ((item[3] - item[1]) as u64))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives::{SLOT_ALL, SLOT_CORNER, SLOT_MIDDLE};

    fn g(area: [i32; 4]) -> GlassRegion {
        GlassRegion {
            rect: area,
            slot: SLOT_MIDDLE,
        }
    }

    fn contains(rois: &[[i32; 4]], x: i32, y: i32) -> bool {
        rois.iter().any(|this_rois| {
            x >= this_rois[0] && x < this_rois[2] && y >= this_rois[1] && y < this_rois[3]
        })
    }

    fn taps_down(amount: f32) -> [[f32; 2]; 5] {
        [
            [0.0, 0.0],
            [-amount, -amount],
            [amount, amount],
            [amount, -amount],
            [-amount, amount],
        ]
    }

    fn taps_up(amount: f32) -> [[f32; 2]; 8] {
        [
            [-2.0 * amount, 0.0],
            [-amount, amount],
            [0.0, 2.0 * amount],
            [amount, amount],
            [2.0 * amount, 0.0],
            [amount, -amount],
            [0.0, -2.0 * amount],
            [-amount, -amount],
        ]
    }

    fn assert_taps_written(
        target_rois: &[[i32; 4]],
        target: LevelSize,
        source_rois: &[[i32; 4]],
        source: LevelSize,
        displacement: f32,
        up: bool,
    ) {
        let h = 0.5 * displacement;
        let taps: Vec<[f32; 2]> = if up {
            taps_up(h).to_vec()
        } else {
            taps_down(h).to_vec()
        };
        for item in target_rois {
            for index in item[1]..item[3] {
                for this_index in item[0]..item[2] {
                    let u = (this_index as f32 + 0.5) / target.width as f32;
                    let v = (index as f32 + 0.5) / target.height as f32;
                    for this_tap in &taps {
                        let sx =
                            (u + this_tap[0] / source.width as f32) * source.width as f32 - 0.5;
                        let sy =
                            (v + this_tap[1] / source.height as f32) * source.height as f32 - 0.5;
                        for (ix, iy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                            let tx = (sx.floor() as i32 + ix).clamp(0, source.width as i32 - 1);
                            let type_id =
                                (sy.floor() as i32 + iy).clamp(0, source.height as i32 - 1);
                            assert!(
                                contains(source_rois, tx, type_id),
                                "tap ({tx},{type_id}) from dst ({this_index},{index}) unwritten, offset {displacement}"
                            );
                        }
                    }
                }
            }
        }
    }

    fn assert_disjoint(rois: &[[i32; 4]]) {
        for index in 0..rois.len() {
            for this_index in index + 1..rois.len() {
                assert!(
                    !overlaps(&rois[index], &rois[this_index]),
                    "{:?} overlaps {:?}",
                    rois[index],
                    rois[this_index]
                );
            }
        }
    }

    fn check(regions: &[GlassRegion], w: u32, number: u32) -> BlurPlan {
        let chosen_plan = BlurPlan::new(regions, SLOT_ALL, w, number);
        let full = LevelSize {
            width: w,
            height: number,
        };
        let sizes = level_sizes(w, number);
        let finals: Vec<[i32; 4]> = regions.iter().map(|region| region.rect).collect();
        assert_taps_written(
            &finals,
            full,
            chosen_plan.rois(2),
            sizes[2],
            chosen_plan.offset,
            true,
        );
        assert_taps_written(
            chosen_plan.rois(2),
            sizes[2],
            chosen_plan.rois(1),
            sizes[1],
            chosen_plan.offset,
            true,
        );
        assert_taps_written(
            chosen_plan.rois(1),
            sizes[1],
            chosen_plan.rois(0),
            sizes[0],
            chosen_plan.offset,
            false,
        );
        assert_taps_written(
            chosen_plan.rois(0),
            sizes[0],
            chosen_plan.frame_rects(),
            full,
            chosen_plan.offset,
            false,
        );
        for index in 0..LEVELS {
            assert_disjoint(chosen_plan.rois(index));
        }
        assert_disjoint(chosen_plan.frame_rects());
        chosen_plan
    }

    #[test]
    fn every_tap_lands_on_a_written_texel_across_sizes() {
        for (w, h) in [
            (1280u32, 720u32),
            (1281, 721),
            (1920, 1080),
            (1279, 1083),
            (3840, 2160),
        ] {
            let ui_scale_result = ui_scale(w, h);
            let sc = |r: [i32; 4]| r.map(|item| (item as f32 * ui_scale_result) as i32);
            check(
                &[g(sc([56, 116, 356, 984])), g(sc([376, 116, 1276, 984]))],
                w,
                h,
            );
            check(&[g([0, 0, w as i32, h as i32])], w, h);
            check(
                &[
                    g([w as i32 - 3, h as i32 - 5, w as i32, h as i32]),
                    g([1, 1, 2, 2]),
                ],
                w,
                h,
            );
        }
    }

    #[test]
    fn adjacent_panels_get_disjoint_rois_and_touching_panels_merge() {
        let chosen_plan = check(
            &[g([112, 232, 712, 1968]), g([752, 232, 2552, 1968])],
            3840,
            2160,
        );
        assert!(chosen_plan.rois(0).len() <= 2);
        let touching = check(
            &[g([112, 232, 712, 1968]), g([716, 232, 2552, 1968])],
            3840,
            2160,
        );
        for index in 0..LEVELS {
            assert_eq!(
                touching.rois(index).len(),
                1,
                "level {index} {:?}",
                touching.rois(index)
            );
        }
    }

    #[test]
    fn distant_panels_stay_separate_and_the_sheet_never_blurs_the_whole_frame() {
        let chosen_plan = check(
            &[g([2496, 0, 3840, 2160]), g([64, 64, 1100, 700])],
            3840,
            2160,
        );
        assert_eq!(chosen_plan.rois(0).len(), 2);
        let full = 1920u64 * 1080 * 2 + 960 * 540;
        assert!(
            chosen_plan.blurred_pixels() < full / 2,
            "{} of {full}",
            chosen_plan.blurred_pixels()
        );
    }

    #[test]
    fn nine_overlapping_inputs_still_fit_and_stay_disjoint() {
        let regions: Vec<GlassRegion> = (0..8)
            .map(|index| g([100 + index * 30, 100, 200 + index * 30, 400]))
            .collect();
        let chosen_plan = check(&regions, 1920, 1080);
        assert_eq!(chosen_plan.rois(0).len(), 1);
    }

    #[test]
    fn hidden_slots_and_tiny_outputs_plan_nothing() {
        assert!(BlurPlan::new(&[], SLOT_ALL, 1920, 1080).is_empty());
        assert!(BlurPlan::new(&[g([0, 0, 100, 100])], SLOT_CORNER, 1920, 1080).is_empty());
        assert!(BlurPlan::new(&[g([0, 0, 32, 32])], SLOT_ALL, 63, 1080).is_empty());
        assert!(!BlurPlan::new(&[g([0, 0, 32, 32])], SLOT_ALL, 64, 64).is_empty());
    }
}
