use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use velo_ui::blur::BlurPlan;
use velo_ui::primitives::{FramePacket, OutputSpec, SLOT_ALL, SLOT_CORNER};
use velo_ui::shade::UiParams;
use velo_ui::text::TextSystem;
use velo_ui::views::{Scene, SceneState, build};
use velo_ui_d3d12::constants::{GlassConstants, UiConstants};
use velo_ui_d3d12::frame::FrameCore;
use velo_ui_d3d12::pass::{Exec, FrameSource, St, TargetPass, Transition, plan_for, record};
use velo_ui_d3d12::ring::TOTAL_BYTES;

struct Counting;

static ARMED: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[derive(Default)]
struct Tally {
    commands: u32,
}

impl Exec for Tally {
    fn transition(&mut self, transitions: &[Transition]) {
        self.commands += transitions.len() as u32;
    }
    fn copy_to_scratch(&mut self, _: [i32; 4]) {
        self.commands += 1;
    }
    fn blur(&mut self, _: usize, _: &GlassConstants, groups: [u32; 3]) {
        self.commands += groups[2];
    }
    fn draw(&mut self, _: &UiConstants, instances: u32) {
        self.commands += instances.min(1);
    }
}

#[test]
fn recording_a_frame_allocates_nothing() {
    let (w, h) = (3840, 2160);
    let specification = OutputSpec::new(w, h, 1);
    let mut contents = TextSystem::new();
    let mut packets: Vec<FramePacket> = (1..=6u64).map(|_| FramePacket::with_capacity()).collect();
    for (index, packet) in packets.iter_mut().enumerate() {
        build(
            Scene::IngameQuicksheetHud,
            packet,
            &mut contents,
            specification,
            index as u64 + 1,
            &SceneState::default(),
        )
        .unwrap();
    }
    let mut ring = vec![0u8; TOTAL_BYTES];
    let mut core = FrameCore::new(specification);
    core.uploaded(contents.atlas().generation(), contents.atlas().revision())
        .unwrap();
    let mut chosen_plan = BlurPlan::default();
    let mut tally = Tally::default();
    let target = TargetPass {
        width: w,
        height: h,
        initial: St::Present,
        final_state: St::Present,
        source: FrameSource::ScratchCopy,
        output_scale: 1.0,
    };
    ALLOCS.store(0, Ordering::Relaxed);
    ARMED.store(true, Ordering::Relaxed);
    let mut fence: u64 = 0;
    for (index, p) in packets.iter().cycle().take(60).enumerate() {
        let gate = if index % 7 == 3 {
            SLOT_CORNER
        } else {
            SLOT_ALL
        };
        if let Some(frame) = core
            .begin(p, gate, fence.saturating_sub(2), &mut ring)
            .unwrap()
        {
            plan_for(&frame, w, h, &mut chosen_plan);
            record(
                &frame,
                &chosen_plan,
                target,
                UiParams::default(),
                &mut tally,
            );
            fence += 1;
            core.commit(fence).unwrap();
        }
    }
    ARMED.store(false, Ordering::Relaxed);
    assert_eq!(ALLOCS.load(Ordering::Relaxed), 0);
    assert!(tally.commands > 0);
}
