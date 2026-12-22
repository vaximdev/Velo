//! One bounded pass on an existing below-normal gameplay worker. Idle
//! claims are outside the compile count so phase drains never wait for them.

use super::super::blobs;
use super::*;
use crate::cardmem;
use crate::host;
use crate::queue;
use crate::uber_guard;
use std::env;

const MAX_ATTEMPTS: usize = 2048;
const BLOB_BYTES: usize = 384 << 20;
pub(super) const GAP: Duration = Duration::from_millis(8);
const RETRY: Duration = Duration::from_millis(500);

fn enabled(ram: Option<u64>, setting: Option<&str>) -> bool {
    ram.is_some_and(|gib| gib > 32) && parse_keep_drawn_pipelines(setting)
}

pub(super) fn idle() -> bool {
    host::world_entered()
        && queue::presented() >= IN_PLAY_AFTER_PRESENTS
        && WAITING.load(Ordering::Relaxed) == 0
        && DONE_WAITERS.load(Ordering::Relaxed) == 0
        && making_now() == 0
}

fn enough_room(space_left: Headroom, video: Option<u64>) -> bool {
    space_left.commit_at_least(LOW_COMMIT_HEADROOM_BYTES)
        && space_left.phys != u64::MAX
        && space_left.phys >= 4 << 30
        && video.is_some_and(|spare| spare >= 1 << 30)
}

fn eligible(waiting: &Pending) -> bool {
    waiting.base.is_none()
        && !waiting.computes()
        && waiting.warmed.load(Ordering::Relaxed)
        && waiting.asked.load(Ordering::Relaxed) == u64::MAX
        && waiting.made.get().is_none()
}

pub(super) struct Pass {
    pending: Option<Vec<Arc<Pending>>>,
    next: Instant,
    remaining: usize,
    kept: usize,
}

impl Pass {
    pub(super) fn new() -> Option<Self> {
        if !enabled(total_ram_gib(), env::var("VELO_PSO_IDLE_HYDRATE").ok().as_deref())
            // The optional specialized bank can translate another shader
            // or create an uncached twin. Leave those pipelines to demand.
            || uber_guard::enabled()
            || demand_only()
            || keep_graphics_pipelines()
            || !keep_lasting_pipelines_enabled()
        {
            return None;
        }
        Some(Self {
            pending: None,
            next: Instant::now() + RETRY,
            remaining: BLOB_BYTES,
            kept: 0,
        })
    }

    pub(super) fn exhausted(&self) -> bool {
        self.remaining == 0 || self.pending.as_ref().is_some_and(Vec::is_empty)
    }

    pub(super) fn delay(&self) -> Duration {
        self.next.saturating_duration_since(Instant::now())
    }

    pub(super) fn postpone(&mut self) {
        self.next = Instant::now() + RETRY;
    }

    pub(super) fn prepare(&mut self) -> bool {
        self.postpone();
        if !enough_room(Headroom::sample(), cardmem::room().1) {
            return false;
        }
        if self.pending.is_some() {
            return true;
        }
        let mut pending: Vec<_> = {
            let Ok(shared) = SHARED.try_lock() else {
                return false;
            };
            shared
                .iter()
                .flat_map(|mapping| mapping.values())
                .filter(|item| eligible(item))
                .take(MAX_ATTEMPTS * 2)
                .cloned()
                .collect()
        };
        // Rank without holding SHARED. Put blocking draws and mesh pipelines
        // at the end so the next pop takes the highest priority candidate.
        pending.sort_unstable_by(|p, q| {
            let priority = |this_pending: &Pending| {
                (
                    this_pending.blocks_draw(),
                    this_pending
                        .shaders
                        .iter()
                        .any(|shader| shader.stage == "mesh"),
                )
            };
            priority(p)
                .cmp(&priority(q))
                .then_with(|| p.key.cmp(&q.key))
        });
        if pending.len() > MAX_ATTEMPTS {
            pending.drain(..pending.len() - MAX_ATTEMPTS);
        }
        tracing::info!(
            candidates = pending.len(),
            "pipelines: idle cached graphics pass (VELO_PSO_IDLE_HYDRATE)"
        );
        self.pending = Some(pending);
        false // Recheck demand and memory after taking the snapshot.
    }

    pub(super) fn claim(
        &mut self,
        _queue: &mut Queue,
        worker_thread: usize,
    ) -> Option<Arc<Pending>> {
        let waiting = self.pending.as_mut()?;
        while let Some(p) = waiting.pop() {
            if p.queue_state.load(Ordering::Relaxed) == NOT_QUEUED && eligible(&p) {
                p.queue_state.store(MAKING, Ordering::Relaxed);
                p.maker.store(worker_id(worker_thread), Ordering::Release);
                return Some(p);
            }
        }
        None
    }

    pub(super) fn make(&mut self, waiting: &Pending) {
        let created = blobs::cached_only(&mut self.remaining, hydrate_can_read, || {
            HostPipeline::new(&waiting.shaders, waiting.graphics.as_deref(), false)
        });
        if let Some(created) = created {
            let previous = KEPT_FOR_DRAWS.fetch_add(1, Ordering::Relaxed);
            if (previous + 1).is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE) {
                refresh_drawn_commit_guard();
            }
            waiting.finish_with(Some(created));
            waiting.maker.store(0, Ordering::Release);
            self.kept += 1;
            if self.kept.is_power_of_two() {
                tracing::info!(
                    kept = self.kept,
                    blob_bytes = BLOB_BYTES - self.remaining,
                    "pipelines: hydrated cached graphics"
                );
            }
        } else {
            {
                let _queue = QUEUE.lock();
                if waiting.asked.load(Ordering::Relaxed) == u64::MAX {
                    // Clear our maker before making the claim available.
                    waiting.maker.store(0, Ordering::Release);
                    waiting.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                    self.next = Instant::now() + GAP;
                    return;
                }
            }
            // A draw won the race with the release. Complete its existing
            // claim normally, so it cannot wait on an abandoned pipeline.
            blobs::in_play(|| waiting.make());
            waiting.maker.store(0, Ordering::Release);
        }
        self.next = Instant::now() + GAP;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_hydration_respects_switch_and_memory_floor() {
        assert!(enabled(Some(63), None));
        assert!(!enabled(Some(63), Some("0")));
        assert!(!enabled(Some(63), Some(" OFF ")));
        assert!(!enabled(Some(32), Some("1")));
        assert!(!enabled(None, Some("1")));
        let roomy = Headroom {
            commit: Some(8 << 30),
            phys: 4 << 30,
        };
        assert!(enough_room(roomy, Some(1 << 30)));
        assert!(!enough_room(roomy, None));
        assert!(!enough_room(
            Headroom {
                phys: u64::MAX,
                ..roomy
            },
            Some(1 << 30)
        ));
    }
}
