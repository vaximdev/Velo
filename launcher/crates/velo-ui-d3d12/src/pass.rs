use velo_ui::blur::{BlurPlan, LEVELS, level_sizes};
use velo_ui::primitives::{MAX_GLASS, SLOT_BITS};
use velo_ui::shade::UiParams;

use crate::constants::{GlassConstants, UiConstants, UiShape};
use crate::frame::Frame;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Res {
    Target,
    Scratch,
    A,
    B,
    C,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum St {
    Present,
    CopySource,
    CopyDest,
    RenderTarget,
    ComputeRead,
    PixelRead,
    Unordered,
}

pub type Transition = (Res, St, St);

pub const SCRATCH_REST: St = St::ComputeRead;
pub const GLASS_REST: St = St::Unordered;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameSource {
    TargetSrv,
    ScratchCopy,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TargetPass {
    pub width: u32,
    pub height: u32,
    pub initial: St,
    pub final_state: St,
    pub source: FrameSource,
    pub output_scale: f32,
}

pub trait Exec {
    fn transition(&mut self, t: &[Transition]);
    fn copy_to_scratch(&mut self, rect: [i32; 4]);
    fn blur(&mut self, level: usize, constants: &GlassConstants, groups: [u32; 3]);
    fn draw(&mut self, constants: &UiConstants, instances: u32);
}

pub const GROUP: u32 = 8;

fn barrier<E: Exec>(exec: &mut E, transitions: &[Transition]) {
    let mut alive = [(Res::Target, St::Present, St::Present); 4];
    let mut n = 0;
    for &(item, origin, destination) in transitions {
        if origin != destination && n < alive.len() {
            alive[n] = (item, origin, destination);
            n += 1;
        }
    }
    if n > 0 {
        exec.transition(&alive[..n]);
    }
}

pub fn glass_constants(
    chosen_plan: &BlurPlan,
    width: u32,
    height: u32,
    level: usize,
    source_scale: f32,
) -> (GlassConstants, [u32; 3]) {
    let sizes = level_sizes(width, height);
    let source = if level == 0 {
        (width, height)
    } else {
        (sizes[level - 1].width, sizes[level - 1].height)
    };
    let target = sizes[level];
    let rois = chosen_plan.rois(level);
    let mut packed = [[0i32; 4]; MAX_GLASS];
    packed[..rois.len()].copy_from_slice(rois);
    let (w, h) = chosen_plan.max_extent(level);
    let constants = GlassConstants {
        src_texel: [1.0 / source.0 as f32, 1.0 / source.1 as f32],
        dst_texel: [1.0 / target.width as f32, 1.0 / target.height as f32],
        offset: chosen_plan.offset,
        src_scale: if level == 0 { source_scale } else { 1.0 },
        roi_count: rois.len() as u32,
        pad: 0,
        rois: packed,
    };
    (
        constants,
        [w.div_ceil(GROUP), h.div_ceil(GROUP), rois.len() as u32],
    )
}

pub fn plan_for(frame: &Frame, width: u32, height: u32, chosen_plan: &mut BlurPlan) {
    chosen_plan.rebuild(frame.shown.glass(), frame.mask, width, height);
}

pub fn record<E: Exec>(
    frame: &Frame,
    chosen_plan: &BlurPlan,
    target: TargetPass,
    parameters: UiParams,
    exec: &mut E,
) -> u32 {
    let (w, h) = (target.width, target.height);
    let c_size = level_sizes(w, h)[2];
    let mut ui_constants = UiConstants::new(
        UiShape {
            width: w,
            height: h,
            glass: (c_size.width, c_size.height),
            blur_offset: chosen_plan.offset,
            output_scale: target.output_scale,
            quad_count: frame.shown.quads,
            clip_count: frame.shown.clips,
        },
        parameters,
    );
    let glass = !chosen_plan.is_empty();
    if glass {
        let read_state = match target.source {
            FrameSource::ScratchCopy => {
                barrier(
                    exec,
                    &[
                        (Res::Target, target.initial, St::CopySource),
                        (Res::Scratch, SCRATCH_REST, St::CopyDest),
                    ],
                );
                for item in chosen_plan.frame_rects() {
                    exec.copy_to_scratch(*item);
                }
                barrier(exec, &[(Res::Scratch, St::CopyDest, SCRATCH_REST)]);
                St::CopySource
            }
            FrameSource::TargetSrv => {
                barrier(exec, &[(Res::Target, target.initial, St::ComputeRead)]);
                St::ComputeRead
            }
        };
        let source_scale = 1.0 / target.output_scale;
        for level in 0..LEVELS {
            let (constants, groups) = glass_constants(chosen_plan, w, h, level, source_scale);
            exec.blur(level, &constants, groups);
            if level < 2 {
                let produced = [Res::A, Res::B][level];
                barrier(exec, &[(produced, St::Unordered, St::ComputeRead)]);
            }
        }
        barrier(
            exec,
            &[
                (Res::C, St::Unordered, St::PixelRead),
                (Res::Target, read_state, St::RenderTarget),
            ],
        );
    } else {
        barrier(exec, &[(Res::Target, target.initial, St::RenderTarget)]);
    }
    let mut draws = 0;
    for (span, bit) in frame.shown.ranges.iter().zip(SLOT_BITS) {
        if frame.mask & bit == 0 || span.len == 0 {
            continue;
        }
        ui_constants.instance_base = span.start;
        exec.draw(&ui_constants, span.len);
        draws += 1;
    }
    let mut tail = [(Res::Target, St::RenderTarget, target.final_state); 4];
    let n = if glass {
        tail[1] = (Res::A, St::ComputeRead, GLASS_REST);
        tail[2] = (Res::B, St::ComputeRead, GLASS_REST);
        tail[3] = (Res::C, St::PixelRead, GLASS_REST);
        4
    } else {
        1
    };
    barrier(exec, &tail[..n]);
    draws
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameCore;
    use crate::ring::TOTAL_BYTES;
    use std::collections::HashMap;
    use velo_ui::primitives::{
        FramePacket, OutputSpec, SLOT_ALL, SLOT_CORNER, SLOT_MIDDLE, SLOT_TOP,
    };
    use velo_ui::text::TextSystem;
    use velo_ui::views::{Scene, SceneState, build};

    #[derive(Default)]
    struct Count {
        transitions: Vec<Transition>,
        copies: Vec<[i32; 4]>,
        blurs: Vec<(usize, [u32; 3], GlassConstants)>,
        draws: Vec<(u32, u32)>,
    }

    impl Exec for Count {
        fn transition(&mut self, this_transitions: &[Transition]) {
            self.transitions.extend_from_slice(this_transitions);
        }
        fn copy_to_scratch(&mut self, area: [i32; 4]) {
            self.copies.push(area);
        }
        fn blur(&mut self, level: usize, glass_constants: &GlassConstants, groups: [u32; 3]) {
            self.blurs.push((level, groups, *glass_constants));
        }
        fn draw(&mut self, ui_constants: &UiConstants, instances: u32) {
            self.draws.push((ui_constants.instance_base, instances));
        }
    }

    const W: u32 = 3840;
    const H: u32 = 2160;

    fn packet(scene: Scene) -> FramePacket {
        let mut contents = TextSystem::new();
        let mut frame_packet = FramePacket::with_capacity();
        build(
            scene,
            &mut frame_packet,
            &mut contents,
            OutputSpec::new(W, H, 1),
            1,
            &SceneState::default(),
        )
        .unwrap();
        frame_packet
    }

    fn frame_of(frame_packet: &FramePacket, gate: u32) -> Frame {
        let mut ring = vec![0u8; TOTAL_BYTES];
        let mut core = FrameCore::new(OutputSpec::new(W, H, 1));
        core.uploaded(
            frame_packet.atlas_generation(),
            frame_packet.atlas_revision(),
        )
        .unwrap();
        core.begin(frame_packet, gate, 0, &mut ring)
            .unwrap()
            .unwrap()
    }

    fn run(frame_packet: &FramePacket, gate: u32, target: TargetPass) -> Count {
        let frame_of_result = frame_of(frame_packet, gate);
        let mut chosen_plan = BlurPlan::default();
        plan_for(&frame_of_result, W, H, &mut chosen_plan);
        let mut total = Count::default();
        record(
            &frame_of_result,
            &chosen_plan,
            target,
            UiParams::default(),
            &mut total,
        );
        total
    }

    fn launcher_target() -> TargetPass {
        TargetPass {
            width: W,
            height: H,
            initial: St::Present,
            final_state: St::Present,
            source: FrameSource::ScratchCopy,
            output_scale: 1.0,
        }
    }

    fn engine_target() -> TargetPass {
        TargetPass {
            initial: St::CopyDest,
            final_state: St::CopyDest,
            ..launcher_target()
        }
    }

    fn replay_states(total: &Count, target: TargetPass) -> HashMap<Res, St> {
        let mut current_state = HashMap::from([
            (Res::Target, target.initial),
            (Res::Scratch, SCRATCH_REST),
            (Res::A, GLASS_REST),
            (Res::B, GLASS_REST),
            (Res::C, GLASS_REST),
        ]);
        for (r, origin, destination) in &total.transitions {
            assert_ne!(origin, destination);
            assert_eq!(current_state[r], *origin, "{r:?}");
            current_state.insert(*r, *destination);
        }
        current_state
    }

    #[test]
    fn compact_hud_is_one_draw_per_visible_slot_without_blur() {
        let packet_result = packet(Scene::IngameCompactHud);
        let run_result = run(&packet_result, SLOT_ALL, engine_target());
        assert!(run_result.blurs.is_empty() && run_result.copies.is_empty());
        assert_eq!(run_result.draws.len(), 2);
        assert_eq!(
            run_result.transitions,
            [
                (Res::Target, St::CopyDest, St::RenderTarget),
                (Res::Target, St::RenderTarget, St::CopyDest)
            ]
        );
    }

    #[test]
    fn launcher_path_copies_roi_into_scratch_and_returns_to_present() {
        let packet_result = packet(Scene::LauncherHome);
        let launcher_target_result = launcher_target();
        let run_result = run(&packet_result, SLOT_ALL, launcher_target_result);
        assert!(!run_result.copies.is_empty());
        assert_eq!(
            run_result
                .blurs
                .iter()
                .map(|blur| blur.0)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
        let first = run_result.transitions[0];
        assert_eq!(first, (Res::Target, St::Present, St::CopySource));
        let current_state = replay_states(&run_result, launcher_target_result);
        assert_eq!(current_state[&Res::Target], St::Present);
        assert_eq!(current_state[&Res::Scratch], SCRATCH_REST);
        assert!(
            [Res::A, Res::B, Res::C]
                .iter()
                .all(|item| current_state[item] == GLASS_REST)
        );
    }

    #[test]
    fn engine_path_goes_copy_dest_to_render_target_and_back() {
        let packet_result = packet(Scene::IngameQuicksheetHud);
        let engine_target_result = engine_target();
        let run_result = run(&packet_result, SLOT_ALL, engine_target_result);
        let current_state = replay_states(&run_result, engine_target_result);
        assert_eq!(current_state[&Res::Target], St::CopyDest);
        assert!(
            run_result
                .transitions
                .iter()
                .any(|transition| transition.0 == Res::Target && transition.2 == St::RenderTarget)
        );
    }

    #[test]
    fn a_target_with_an_srv_skips_the_copy() {
        let packet_result = packet(Scene::IngameQuicksheetHud);
        let target_pass = TargetPass {
            initial: St::RenderTarget,
            final_state: St::RenderTarget,
            source: FrameSource::TargetSrv,
            ..launcher_target()
        };
        let run_result = run(&packet_result, SLOT_ALL, target_pass);
        assert!(run_result.copies.is_empty());
        assert_eq!(run_result.blurs.len(), 3);
        assert_eq!(
            replay_states(&run_result, target_pass)[&Res::Target],
            St::RenderTarget
        );
    }

    #[test]
    fn rois_travel_in_root_constants_per_level() {
        let packet_result = packet(Scene::IngameQuicksheetHud);
        let frame_of_result = frame_of(&packet_result, SLOT_ALL);
        let mut chosen_plan = BlurPlan::default();
        plan_for(&frame_of_result, W, H, &mut chosen_plan);
        let run_result = run(&packet_result, SLOT_ALL, engine_target());
        for (level, groups, k) in &run_result.blurs {
            let rois = chosen_plan.rois(*level);
            assert_eq!(k.roi_count as usize, rois.len());
            assert_eq!(&k.rois[..rois.len()], rois);
            assert_eq!(groups[2] as usize, rois.len());
            assert!(k.rois[rois.len()..].iter().all(|item| *item == [0; 4]));
        }
        assert_eq!(run_result.blurs[0].2.src_scale, 1.0);
    }

    #[test]
    fn hdr_scale_normalises_the_blur_source() {
        let packet_result = packet(Scene::IngameQuicksheetHud);
        let target_pass = TargetPass {
            output_scale: 2.5,
            ..engine_target()
        };
        let run_result = run(&packet_result, SLOT_ALL, target_pass);
        assert_eq!(run_result.blurs[0].2.src_scale, 0.4);
        assert_eq!(run_result.blurs[1].2.src_scale, 1.0);
    }

    #[test]
    fn combined_then_corner_then_off_never_draws_a_hidden_slot() {
        let packet_result = packet(Scene::IngameQuicksheetHud);
        let spans = *packet_result.ranges();
        let middle = spans[0];
        let corner = spans[1];
        assert!(middle.len > 0 && corner.len > 0);
        let everything = run(&packet_result, SLOT_MIDDLE | SLOT_CORNER, engine_target());
        assert_eq!(
            everything.draws,
            [(middle.start, middle.len), (corner.start, corner.len)]
        );
        assert!(!everything.blurs.is_empty());
        let only_corner = run(&packet_result, SLOT_CORNER, engine_target());
        assert_eq!(only_corner.draws, [(corner.start, corner.len)]);
        assert!(only_corner.blurs.is_empty());
        let mut ring = vec![0u8; TOTAL_BYTES];
        let mut core = FrameCore::new(OutputSpec::new(W, H, 1));
        assert_eq!(core.begin(&packet_result, 0, 0, &mut ring), Ok(None));
        let top_only = run(&packet_result, SLOT_TOP, engine_target());
        assert!(top_only.draws.is_empty() && top_only.blurs.is_empty());
    }

    #[test]
    fn draws_stay_inside_the_packet() {
        for scene in Scene::ALL {
            let packet_result = packet(scene);
            let run_result = run(&packet_result, SLOT_ALL, engine_target());
            let n = packet_result.quads().len() as u32;
            assert_eq!(run_result.draws.iter().map(|draw| draw.1).sum::<u32>(), n);
            assert!(run_result.draws.iter().all(|(b, k)| b + k <= n));
        }
    }
}
