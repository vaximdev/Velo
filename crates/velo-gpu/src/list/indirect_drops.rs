//! DropKey attribution for the command list's indirect entry points.

use std::collections::HashMap;
use std::fmt::Write;
use std::mem;
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, Instant};

pub(crate) const LOG_TARGET: &str = "velo_gpu::host::indirect_drops";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Reason {
    BeingMade,
    PipelineUnavailable,
    Skipped,
    Builder,
    NoPipeline,
    MeshIndirectUnsupported,
    InvalidSignature,
    UnsupportedSignature,
    InvalidBuffer,
    NoHostList,
    PipelineMismatch,
    ArgumentsOutsideBuffers,
    CountOutsideBuffers,
    NoHostSignature,
    ClampFailed,
    BindFailed,
}

impl Reason {
    fn as_str(self) -> &'static str {
        match self {
            Self::BeingMade => "being_made",
            Self::PipelineUnavailable => "pipeline_unavailable",
            Self::Skipped => "skipped",
            Self::Builder => "builder",
            Self::NoPipeline => "no_pipeline",
            Self::MeshIndirectUnsupported => "mesh_indirect_unsupported",
            Self::InvalidSignature => "invalid_signature",
            Self::UnsupportedSignature => "unsupported_signature",
            Self::InvalidBuffer => "invalid_buffer",
            Self::NoHostList => "no_host_list",
            Self::PipelineMismatch => "pipeline_mismatch",
            Self::ArgumentsOutsideBuffers => "arguments_outside_buffers",
            Self::CountOutsideBuffers => "count_outside_buffers",
            Self::NoHostSignature => "no_host_signature",
            Self::ClampFailed => "clamp_failed",
            Self::BindFailed => "bind_failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct DropKey {
    pipeline: Option<u128>,
    first_shader: Option<u64>,
    kind: Option<u32>,
    reason: Reason,
}

#[derive(Default)]
struct Counts {
    keys: HashMap<DropKey, u64>,
    overflow: u64,
    reported: Option<Instant>,
}

const KEY_LIMIT: usize = 128;
const SHOWN: usize = 8;

impl Counts {
    fn add(&mut self, drop: DropKey) {
        if let Some(total) = self.keys.get_mut(&drop) {
            *total += 1;
        } else if self.keys.len() < KEY_LIMIT {
            self.keys.insert(drop, 1);
        } else {
            self.overflow += 1;
        }
    }

    fn take(&mut self, current_time: Instant) -> Option<(HashMap<DropKey, u64>, u64)> {
        if self.keys.is_empty()
            || self.reported.is_some_and(|previous| {
                current_time.duration_since(previous) < Duration::from_secs(1)
            })
        {
            return None;
        }
        self.reported = Some(current_time);
        Some((mem::take(&mut self.keys), mem::take(&mut self.overflow)))
    }
}

static COUNTS: Mutex<Option<Counts>> = Mutex::new(None);

/// Only called after an indirect operation has been dropped.
#[cold]
pub(crate) fn note(
    category: Option<u32>,
    reason: Reason,
    identify: impl FnOnce() -> (Option<u128>, Option<u64>),
) {
    if !tracing::enabled!(target: LOG_TARGET, tracing::Level::DEBUG) {
        return;
    }
    let (pipeline, first_shader) = identify();
    let mut lock_guard = COUNTS.lock().unwrap_or_else(|error| error.into_inner());
    lock_guard.get_or_insert_with(Counts::default).add(DropKey {
        pipeline,
        first_shader,
        kind: category.map(|category| if category == 105 { 2 } else { category }),
        reason,
    });
}

/// At most one process-wide summary per second, even with multiple swap chains.
pub(crate) fn take_summary() -> Option<String> {
    let (keys, overflow) = {
        let mut lock_guard = match COUNTS.try_lock() {
            Ok(lock_guard) => lock_guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        lock_guard.as_mut()?.take(Instant::now())?
    };
    Some(summary(keys, overflow))
}

fn summary(keys: HashMap<DropKey, u64>, overflow: u64) -> String {
    let mut keys: Vec<_> = keys.into_iter().collect();
    keys.sort_unstable_by(|first, second| {
        second.1.cmp(&first.1).then_with(|| first.0.cmp(&second.0))
    });
    let total = keys.iter().map(|(_, n)| n).sum::<u64>() + overflow;
    let mut text_line = format!("{total} calls");
    for (drop, count) in keys.iter().take(SHOWN) {
        let pipeline = drop.pipeline.map_or_else(
            || "-".to_owned(),
            |this_pipeline| format!("{this_pipeline:032x}"),
        );
        let shader = drop.first_shader.map_or_else(
            || "-".to_owned(),
            |this_first_shader| format!("{this_first_shader:016x}"),
        );
        let category = match drop.kind {
            Some(0) => "draw",
            Some(1) => "draw_indexed",
            Some(2) => "dispatch",
            Some(10) => "dispatch_mesh",
            Some(raw_value) => {
                let _ = write!(
                    text_line,
                    " kind_{raw_value}/{}/{pipeline}/{shader}={count}",
                    drop.reason.as_str()
                );
                continue;
            }
            None => "unknown",
        };
        let _ = write!(
            text_line,
            " {category}/{}/{pipeline}/{shader}={count}",
            drop.reason.as_str()
        );
    }
    let another: u64 = keys.iter().skip(SHOWN).map(|(_, n)| n).sum();
    if another != 0 || overflow != 0 {
        let _ = write!(text_line, " other={another} overflow={overflow}");
    }
    text_line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drop(pipeline: u128, reason: Reason) -> DropKey {
        DropKey {
            pipeline: Some(pipeline),
            first_shader: Some(0x456),
            kind: Some(2),
            reason,
        }
    }

    #[test]
    fn indirect_drop_summary_separates_pipeline_and_reason_and_drains_on_cadence() {
        let current_time = Instant::now();
        let mut counts = Counts::default();
        assert!(counts.take(current_time).is_none());
        counts.add(drop(1, Reason::BeingMade));
        counts.add(drop(1, Reason::BeingMade));
        counts.add(drop(1, Reason::Skipped));
        counts.add(drop(2, Reason::BeingMade));

        let (keys, overflow) = counts.take(current_time).unwrap();
        assert_eq!(keys.len(), 3);
        let text_line = summary(keys, overflow);
        assert!(text_line.starts_with(
            "4 calls dispatch/being_made/00000000000000000000000000000001/0000000000000456=2 "
        ));
        assert!(
            text_line
                .contains("dispatch/skipped/00000000000000000000000000000001/0000000000000456=1")
        );
        assert!(
            text_line.contains(
                "dispatch/being_made/00000000000000000000000000000002/0000000000000456=1"
            )
        );

        counts.add(drop(1, Reason::Skipped));
        assert!(
            counts
                .take(current_time + Duration::from_millis(999))
                .is_none()
        );
        let (keys, _) = counts.take(current_time + Duration::from_secs(1)).unwrap();
        assert_eq!(keys[&drop(1, Reason::Skipped)], 1);
        assert!(counts.take(current_time + Duration::from_secs(2)).is_none());
    }

    #[test]
    fn indirect_drop_summary_bounds_detail_and_preserves_the_total() {
        let mut counts = Counts::default();
        for pipeline in 0..KEY_LIMIT + 2 {
            counts.add(drop(pipeline as u128, Reason::Skipped));
        }
        counts.add(drop(1, Reason::Skipped));
        let (keys, overflow) = counts.take(Instant::now()).unwrap();
        assert_eq!(keys.len(), KEY_LIMIT);
        assert_eq!(overflow, 2);
        let text_line = summary(keys, overflow);
        assert!(text_line.starts_with(&format!("{} calls ", KEY_LIMIT + 3)));
        assert_eq!(text_line.matches("dispatch/skipped/").count(), SHOWN);
        assert!(text_line.ends_with(&format!("other={} overflow=2", KEY_LIMIT - SHOWN)));
    }
}
