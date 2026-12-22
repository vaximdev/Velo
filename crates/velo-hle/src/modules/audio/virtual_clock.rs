//! Deterministic audio scheduling checks. Time advances only to a producer
//! wake, worker completion, or device deadline.

use std::f32::consts::TAU;
const MIX_BLOCK: usize = 256;
const DEVICE_FRAMES: usize = 480;
const MIX_PERIOD_US: u64 = 5_333;
const DEVICE_PERIOD_US: u64 = 10_000;
const DSP_PERIOD_US: u64 = 21_333;

#[derive(Clone, Copy)]
enum Pacing {
    Exact,
    CoarseSleep,
    HighResDeadline,
    Preempted,
}

impl Pacing {
    fn wake(self, block: u64) -> u64 {
        match self {
            Self::Exact => block * MIX_PERIOD_US,
            Self::CoarseSleep => block * 8_200,
            Self::HighResDeadline => block * MIX_PERIOD_US,
            Self::Preempted => block * MIX_PERIOD_US + if block % 4 == 3 { 3_000 } else { 0 },
        }
    }
}

#[derive(Default)]
struct DeviceRun {
    missing: usize,
    zero: usize,
    partial: usize,
}

fn render(pacing: Pacing, initial_buffer: usize, periods: u64) -> DeviceRun {
    let mut following = 0;
    let mut buffered = initial_buffer;
    let mut run = DeviceRun::default();
    for period in 1..=periods {
        while pacing.wake(following) <= period * DEVICE_PERIOD_US {
            buffered += MIX_BLOCK;
            following += 1;
        }
        let frames = buffered.min(DEVICE_FRAMES);
        buffered -= frames;
        run.missing += DEVICE_FRAMES - frames;
        run.zero += usize::from(frames == 0);
        run.partial += usize::from((1..DEVICE_FRAMES).contains(&frames));
    }
    run
}

#[test]
fn high_resolution_pacing_preserves_device_frame_continuity() {
    let baseline = render(Pacing::Exact, 0, 200);
    let precise = render(Pacing::HighResDeadline, 0, 200);
    let coarse = render(Pacing::CoarseSleep, 0, 200);
    assert_eq!(
        (
            baseline.missing,
            precise.missing,
            precise.partial,
            precise.zero
        ),
        (0, 0, 0, 0)
    );
    let fraction = coarse.missing as f64 / (DEVICE_FRAMES * 200) as f64;
    assert!(
        (0.34..0.37).contains(&fraction),
        "coarse sleep missing frames: {fraction}"
    );
    // A spatial writer may substitute an entirely silent update. This fake
    // endpoint consumes partially filled periods and counts missing frames.
    assert!(coarse.partial > 0);
}

#[test]
fn bounded_device_buffer_absorbs_scripted_mixer_preemption() {
    let need = (0..=DEVICE_FRAMES)
        .find(|&frames| render(Pacing::Preempted, frames, 200).missing == 0)
        .expect("buffer able to mask the scripted wake delays");
    assert!(need > 0 && need <= MIX_BLOCK);
    assert!(render(Pacing::Preempted, need - 1, 200).missing > 0);
}

fn find_clicks(pcm: &[f32]) -> Vec<usize> {
    let second: Vec<_> = pcm
        .windows(3)
        .map(|pair| pair[2] - 2.0 * pair[1] + pair[0])
        .collect();
    let mut clicks = Vec::new();
    let mut latest = None;
    for (index, current) in second.iter().enumerate() {
        let low = index.saturating_sub(32);
        let high = (index + 33).min(second.len());
        let average = second[low..high]
            .iter()
            .map(|item| item * item)
            .sum::<f32>()
            / (high - low) as f32;
        if current.abs() > (5.0 * average.sqrt()).max(1e-5) {
            // The two edges of one missing block are one dropout.
            if latest.is_none_or(|previous| index - previous > MIX_BLOCK + 2) {
                clicks.push(index + 1);
            }
            latest = Some(index);
        }
    }
    clicks
}

fn tone(frame: usize) -> f32 {
    (frame as f32 * TAU * (440.0 / 48_000.0)).sin()
}

#[test]
fn discontinuity_detector_has_step_and_dropout_positive_controls() {
    let pcm: Vec<_> = (0..2_048).map(tone).collect();
    assert!(find_clicks(&pcm).is_empty());
    let mut step = pcm.clone();
    step[1_028..].iter_mut().for_each(|item| *item += 0.5);
    assert_eq!(find_clicks(&step).len(), 1);
    let mut discarded = pcm.clone();
    discarded[1_028..1_028 + MIX_BLOCK].fill(0.0);
    assert_eq!(find_clicks(&discarded).len(), 1);
    assert_eq!((step.len(), discarded.len()), (pcm.len(), pcm.len()));
}

fn completion_times(workers: usize, streams: usize, submitted: u64, work_us: u64) -> Vec<u64> {
    let mut free = vec![submitted; workers];
    (0..streams)
        .map(|stream| {
            let queue = &mut free[stream % workers];
            *queue += work_us;
            *queue
        })
        .collect()
}

#[test]
fn two_dsp_workers_keep_four_reverb_streams_within_the_next_block() {
    const WORK_US: u64 = 6_000;
    let missed = |workers| {
        completion_times(workers, 4, 0, WORK_US)
            .into_iter()
            .filter(|&finished| finished > DSP_PERIOD_US)
            .count()
    };
    assert_eq!(missed(1), 1);
    #[cfg(windows)]
    let workers = crate::modules::apu::workers::Pool::Dsp.count(12);
    #[cfg(not(windows))]
    let workers = 2;
    assert_eq!(missed(workers), 0);
}

#[test]
fn opus_queue_preserves_packet_order_when_a_deadline_poll_is_pending() {
    use std::collections::VecDeque;

    let mut finished = 0;
    let mut waiting = 0;
    let mut queue = VecDeque::new();
    let mut pcm = Vec::new();
    let mut consume = |packet| pcm.extend((packet * MIX_BLOCK..(packet + 1) * MIX_BLOCK).map(tone));
    for packet in 0..12 {
        let submitted = packet as u64 * MIX_PERIOD_US;
        let workload = if packet % 4 == 3 { 6_000 } else { 2_000 };
        finished = finished.max(submitted) + workload;
        queue.push_back((packet, finished));
        let poll = submitted + MIX_PERIOD_US;
        while queue.front().is_some_and(|&(_, prepared)| prepared <= poll) {
            consume(queue.pop_front().unwrap().0);
        }
        waiting += usize::from(!queue.is_empty());
    }
    queue.into_iter().for_each(|(packet, _)| consume(packet));
    assert_eq!(waiting, 3);
    assert_eq!(pcm, (0..12 * MIX_BLOCK).map(tone).collect::<Vec<_>>());
    assert!(find_clicks(&pcm).is_empty());
}
