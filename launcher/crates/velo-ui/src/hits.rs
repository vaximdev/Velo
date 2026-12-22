use crate::primitives::{PacketError, Rect, SLOT_ALL, Stamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Row,
    Label,
    Value,
    StepLeft,
    StepRight,
    SliderTrack,
    SliderKnob,
    Toggle,
    Button,
    Tab,
    Chip,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub node: u32,
    pub part: Part,
    pub rect: Rect,
    pub clip: Rect,
    pub stamp: Stamp,
    pub slot: u32,
}

#[derive(Clone, Debug, Default)]
pub struct HitMap {
    stamp: Stamp,
    slot: u32,
    hits: Vec<Hit>,
}

pub const MAX_HITS: usize = 1024;
pub const SLIDER_GRAB_MARGIN_PX: f32 = 6.0;
pub const SLIDER_KNOB_RADIUS_PX: f32 = 11.0;

impl HitMap {
    pub fn with_capacity(number: usize) -> Self {
        Self {
            stamp: Stamp::default(),
            slot: SLOT_ALL,
            hits: Vec::with_capacity(number),
        }
    }

    pub fn copy_display(&mut self, another: &Self) {
        self.stamp = another.stamp;
        self.slot = another.slot;
        self.hits.clone_from(&another.hits);
    }
    pub fn reset(&mut self, timestamp: Stamp) {
        self.stamp = timestamp;
        self.slot = SLOT_ALL;
        self.hits.clear();
    }

    pub fn stamp(&self) -> Stamp {
        self.stamp
    }

    pub fn restamp(&mut self, timestamp: Stamp) {
        self.stamp = timestamp;
        for hit in &mut self.hits {
            hit.stamp = timestamp;
        }
    }

    pub fn set_slot(&mut self, slot: u32) {
        self.slot = slot;
    }

    pub fn len(&self) -> usize {
        self.hits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    pub fn push(
        &mut self,
        node: u32,
        piece: Part,
        area: Rect,
        clip: Rect,
    ) -> Result<(), PacketError> {
        if self.hits.len() >= MAX_HITS {
            return Err(PacketError::HitsFull);
        }
        self.hits.push(Hit {
            node,
            part: piece,
            rect: area,
            clip,
            stamp: self.stamp,
            slot: self.slot,
        });
        Ok(())
    }

    pub fn push_slider(
        &mut self,
        node: u32,
        track: Rect,
        knob_x: f32,
        clip: Rect,
        factor: f32,
    ) -> Result<(), PacketError> {
        let m = SLIDER_GRAB_MARGIN_PX * factor;
        let r = SLIDER_KNOB_RADIUS_PX * factor;
        let cy = track.y + track.h * 0.5;
        self.push(
            node,
            Part::SliderTrack,
            Rect::new(
                track.x - m,
                track.y - m,
                track.w + 2.0 * m,
                track.h + 2.0 * m,
            ),
            clip,
        )?;
        self.push(
            node,
            Part::SliderKnob,
            Rect::new(knob_x - r, cy - r, 2.0 * r, 2.0 * r),
            clip,
        )
    }

    pub fn push_row(
        &mut self,
        node: u32,
        table_row: Rect,
        split_x: f32,
        clip: Rect,
    ) -> Result<(), PacketError> {
        self.push(
            node,
            Part::Label,
            Rect::new(table_row.x, table_row.y, split_x - table_row.x, table_row.h),
            clip,
        )?;
        self.push(
            node,
            Part::Value,
            Rect::new(
                split_x,
                table_row.y,
                table_row.right() - split_x,
                table_row.h,
            ),
            clip,
        )
    }

    pub fn push_stepper(
        &mut self,
        node: u32,
        table_row: Rect,
        split_x: f32,
        clip: Rect,
    ) -> Result<(), PacketError> {
        let mid = split_x + (table_row.right() - split_x) * 0.5;
        self.push(
            node,
            Part::Label,
            Rect::new(table_row.x, table_row.y, split_x - table_row.x, table_row.h),
            clip,
        )?;
        self.push(
            node,
            Part::StepLeft,
            Rect::new(split_x, table_row.y, mid - split_x, table_row.h),
            clip,
        )?;
        self.push(
            node,
            Part::StepRight,
            Rect::new(mid, table_row.y, table_row.right() - mid, table_row.h),
            clip,
        )
    }

    pub fn test(&self, x: f32, y: f32, displayed: Stamp, slot_mask: u32) -> Option<Hit> {
        if self.stamp != displayed {
            return None;
        }
        self.hits
            .iter()
            .rev()
            .filter(|hit| hit.stamp == displayed && hit.slot & slot_mask != 0)
            .find(|hit| hit.rect.contains(x, y) && hit.clip.contains(x, y))
            .copied()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Hit> {
        self.hits.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primitives::{SLOT_CORNER, SLOT_MIDDLE};

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1920.0, 1080.0);
    const S7: Stamp = Stamp {
        epoch: 1,
        revision: 7,
    };

    fn map() -> HitMap {
        let mut hit_map = HitMap::with_capacity(8);
        hit_map.reset(S7);
        hit_map
    }

    #[test]
    fn last_drawn_wins_on_overlap() {
        let mut map_result = map();
        map_result
            .push(1, Part::Row, Rect::new(0.0, 0.0, 400.0, 100.0), SCREEN)
            .unwrap();
        map_result
            .push(2, Part::Button, Rect::new(100.0, 20.0, 50.0, 50.0), SCREEN)
            .unwrap();
        assert_eq!(
            map_result
                .test(120.0, 40.0, S7, SLOT_ALL)
                .map(|item| item.node),
            Some(2)
        );
        assert_eq!(
            map_result
                .test(10.0, 40.0, S7, SLOT_ALL)
                .map(|item| item.node),
            Some(1)
        );
    }

    #[test]
    fn label_and_value_halves_are_distinct_parts() {
        let mut map_result = map();
        map_result
            .push_row(4, Rect::new(100.0, 200.0, 800.0, 64.0), 500.0, SCREEN)
            .unwrap();
        assert_eq!(
            map_result
                .test(499.0, 230.0, S7, SLOT_ALL)
                .map(|item| item.part),
            Some(Part::Label)
        );
        assert_eq!(
            map_result
                .test(500.0, 230.0, S7, SLOT_ALL)
                .map(|item| item.part),
            Some(Part::Value)
        );
        assert_eq!(
            map_result
                .test(899.0, 263.0, S7, SLOT_ALL)
                .map(|item| item.part),
            Some(Part::Value)
        );
        assert_eq!(map_result.test(900.0, 230.0, S7, SLOT_ALL), None);
    }

    #[test]
    fn stepper_value_halves_are_disjoint() {
        let mut map_result = map();
        map_result
            .push_stepper(4, Rect::new(100.0, 200.0, 800.0, 64.0), 500.0, SCREEN)
            .unwrap();
        assert_eq!(
            map_result
                .test(699.0, 230.0, S7, SLOT_ALL)
                .map(|item| item.part),
            Some(Part::StepLeft)
        );
        assert_eq!(
            map_result
                .test(700.0, 230.0, S7, SLOT_ALL)
                .map(|item| item.part),
            Some(Part::StepRight)
        );
        let pieces: Vec<_> = map_result.iter().map(|item| item.part).collect();
        assert!(!pieces.contains(&Part::Value));
    }

    #[test]
    fn slider_track_has_a_grab_margin_and_the_knob_is_hittable() {
        let mut map_result = map();
        let track = Rect::new(100.0, 100.0, 300.0, 4.0);
        map_result
            .push_slider(9, track, 250.0, SCREEN, 1.0)
            .unwrap();
        assert_eq!(
            map_result
                .test(95.0, 101.0, S7, SLOT_ALL)
                .map(|item| item.node),
            Some(9)
        );
        assert_eq!(
            map_result
                .test(100.0, 109.0, S7, SLOT_ALL)
                .map(|item| item.node),
            Some(9)
        );
        assert_eq!(
            map_result
                .test(250.0, 112.5, S7, SLOT_ALL)
                .map(|item| item.part),
            Some(Part::SliderKnob)
        );
        assert_eq!(map_result.test(100.0, 110.5, S7, SLOT_ALL), None);
        assert_eq!(map_result.test(93.9, 101.0, S7, SLOT_ALL), None);
        let mut m4k = map();
        m4k.push_slider(9, track.scaled(2.0), 500.0, SCREEN.scaled(2.0), 2.0)
            .unwrap();
        assert_eq!(
            m4k.test(189.0, 201.0, S7, SLOT_ALL).map(|item| item.node),
            Some(9)
        );
        assert_eq!(m4k.test(187.9, 201.0, S7, SLOT_ALL), None);
    }

    #[test]
    fn clip_hides_hits_outside_the_scroll_view() {
        let mut map_result = map();
        map_result
            .push(
                3,
                Part::Row,
                Rect::new(0.0, 900.0, 400.0, 100.0),
                Rect::new(0.0, 0.0, 1920.0, 950.0),
            )
            .unwrap();
        assert!(map_result.test(10.0, 920.0, S7, SLOT_ALL).is_some());
        assert!(map_result.test(10.0, 960.0, S7, SLOT_ALL).is_none());
    }

    #[test]
    fn stale_revisions_and_epochs_never_answer() {
        let mut map_result = map();
        map_result
            .push(1, Part::Row, Rect::new(0.0, 0.0, 10.0, 10.0), SCREEN)
            .unwrap();
        assert!(
            map_result
                .test(
                    5.0,
                    5.0,
                    Stamp {
                        epoch: 1,
                        revision: 6
                    },
                    SLOT_ALL
                )
                .is_none()
        );
        assert!(
            map_result
                .test(
                    5.0,
                    5.0,
                    Stamp {
                        epoch: 2,
                        revision: 7
                    },
                    SLOT_ALL
                )
                .is_none()
        );
        assert!(map_result.test(5.0, 5.0, S7, SLOT_ALL).is_some());
    }

    #[test]
    fn hidden_slots_never_answer() {
        let mut map_result = map();
        map_result.set_slot(SLOT_MIDDLE);
        map_result
            .push(1, Part::Row, Rect::new(0.0, 0.0, 10.0, 10.0), SCREEN)
            .unwrap();
        assert!(map_result.test(5.0, 5.0, S7, SLOT_CORNER).is_none());
        assert!(map_result.test(5.0, 5.0, S7, SLOT_MIDDLE).is_some());
    }

    #[test]
    fn restamping_moves_every_hit_to_the_new_revision() {
        let mut map_result = map();
        map_result
            .push(1, Part::Row, Rect::new(0.0, 0.0, 10.0, 10.0), SCREEN)
            .unwrap();
        let s8 = Stamp {
            epoch: 1,
            revision: 8,
        };
        map_result.restamp(s8);
        assert!(map_result.test(5.0, 5.0, S7, SLOT_ALL).is_none());
        assert_eq!(
            map_result
                .test(5.0, 5.0, s8, SLOT_ALL)
                .map(|item| item.stamp),
            Some(s8)
        );
    }

    #[test]
    fn hit_map_is_bounded() {
        let mut map_result = map();
        for index in 0..MAX_HITS {
            map_result
                .push(index as u32, Part::Row, SCREEN, SCREEN)
                .unwrap();
        }
        assert_eq!(
            map_result.push(0, Part::Row, SCREEN, SCREEN),
            Err(PacketError::HitsFull)
        );
    }
}
