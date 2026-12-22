use std::sync::Mutex;
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::thread::{Builder, JoinHandle};

const REAP_QUEUE: usize = 32;

/// Each message owns one completed lease. A full or failed worker falls back
/// to the caller, outside the list-pool mutex.
pub(super) struct Reaper<T> {
    send: Option<SyncSender<T>>,
    worker: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Reaper<T> {
    pub(super) fn start() -> Option<Self> {
        let (send, receive) = sync_channel(REAP_QUEUE);
        let worker_thread = Builder::new()
            .name("velo-submit-reap".into())
            .spawn(move || {
                for item in receive {
                    drop(item);
                }
            })
            .inspect_err(|error| tracing::warn!(%error, "submit: allocator reaper unavailable"))
            .ok()?;
        Some(Self {
            send: Some(send),
            worker: Some(worker_thread),
        })
    }

    pub(super) fn defer(&self, item: T) {
        // TrySendError owns the lease on failure, so dropping the result
        // takes the same synchronous path as a submission with offload off.
        drop(self.send.as_ref().expect("live reaper").try_send(item));
    }
}

impl<T> Drop for Reaper<T> {
    fn drop(&mut self) {
        drop(self.send.take());
        if let Some(worker_thread) = self.worker.take() {
            let _ = worker_thread.join();
        }
    }
}

pub(super) fn take_completed<T>(location: u64, finished: u64, slot: &mut Option<T>) -> Option<T> {
    if location <= finished {
        slot.take()
    } else {
        None
    }
}

/// One allocation either underway or ready, per Host. Neither the consumer
/// nor the worker holds the consumer mutex during resource creation.
pub(super) struct Spare<T> {
    request: Option<SyncSender<()>>,
    ready: Mutex<Receiver<Option<T>>>,
    worker: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Spare<T> {
    pub(super) fn start(mut make: impl FnMut() -> Option<T> + Send + 'static) -> Option<Self> {
        let (request, requests) = sync_channel(1);
        let (publish, prepared) = sync_channel(1);
        request.try_send(()).expect("empty request channel");
        let worker_thread = Builder::new()
            .name("velo-submit-spare".into())
            .spawn(move || {
                for () in requests {
                    if publish.try_send(make()).is_err() {
                        break;
                    }
                }
            })
            .inspect_err(|error| tracing::warn!(%error, "submit: upload arena prefill unavailable"))
            .ok()?;
        Some(Self {
            request: Some(request),
            ready: Mutex::new(prepared),
            worker: Some(worker_thread),
        })
    }

    pub(super) fn try_take(&self, reuse: impl FnOnce() -> Option<T>) -> Option<T> {
        // A warm pool must win over the reserved upload. Otherwise every
        // arena rollover takes the spare and triggers another allocation.
        if let Some(reused) = reuse() {
            return Some(reused);
        }
        let prepared = self.ready.try_lock().ok()?;
        match prepared.try_recv() {
            // Exactly one refill request per consumed reply, including a
            // failed allocation. Calls while it is underway use the ordinary
            // path and do not trigger additional background allocations.
            Ok(spare) => {
                let _ = self.request.as_ref().expect("live spare").try_send(());
                spare
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }
}

impl<T> Drop for Spare<T> {
    fn drop(&mut self) {
        drop(self.request.take());
        if let Some(worker_thread) = self.worker.take() {
            let _ = worker_thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Sender;
    use std::thread;
    use std::thread::ThreadId;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn only_the_completed_prefix_can_leave_a_pool() {
        let mut slots = [Some(1), Some(2), Some(3)];
        assert_eq!(take_completed(4, 3, &mut slots[0]), None);
        assert_eq!(take_completed(3, 3, &mut slots[1]), Some(2));
        assert_eq!(take_completed(2, 3, &mut slots[2]), Some(3));
        assert_eq!(take_completed(3, 3, &mut slots[1]), None);
        assert_eq!(take_completed(4, 4, &mut slots[0]), Some(1));
    }

    struct DropNotice(usize, Sender<(usize, ThreadId)>, Option<Receiver<()>>);

    impl Drop for DropNotice {
        fn drop(&mut self) {
            let _ = self.1.send((self.0, thread::current().id()));
            if let Some(release) = self.2.take() {
                let _ = release.recv_timeout(WAIT);
            }
        }
    }

    #[test]
    fn queue_caps_at_thirty_two_with_one_active_and_drains_on_drop() {
        let reaper = Reaper::start().unwrap();
        let (completed, drops) = std::sync::mpsc::channel();
        let (unblock, blocked) = sync_channel(1);
        reaper.defer(DropNotice(0, completed.clone(), Some(blocked)));
        let (first, worker_thread) = drops.recv_timeout(WAIT).unwrap();
        assert_eq!(first, 0);
        let caller = thread::current().id();
        assert_ne!(worker_thread, caller);
        for index in 1..=32 {
            reaper.defer(DropNotice(index, completed.clone(), None));
        }
        reaper.defer(DropNotice(33, completed, None));
        assert_eq!(drops.recv_timeout(WAIT).unwrap(), (33, caller));
        assert!(drops.try_recv().is_err());
        unblock.send(()).unwrap();
        drop(reaper);
        assert_eq!(
            drops.into_iter().collect::<Vec<_>>(),
            (1..=32)
                .map(|index| (index, worker_thread))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn disconnected_reaper_drops_on_the_caller() {
        let (send, receive) = sync_channel(1);
        drop(receive);
        let reaper = Reaper {
            send: Some(send),
            worker: None,
        };
        let (completed, drops) = std::sync::mpsc::channel();
        reaper.defer(DropNotice(7, completed, None));
        assert_eq!(
            drops.recv_timeout(WAIT).unwrap(),
            (7, thread::current().id())
        );
    }

    #[test]
    fn prefill_has_one_outstanding_request_and_misses_without_waiting() {
        let (started, starts) = std::sync::mpsc::channel();
        let (unblock, allowed) = sync_channel(1);
        let mut generation = 0;
        let spare = Spare::start(move || {
            generation += 1;
            let _ = started.send(generation);
            allowed.recv_timeout(WAIT).ok()?;
            Some(generation)
        })
        .unwrap();
        assert_eq!(starts.recv_timeout(WAIT).unwrap(), 1);
        assert_eq!(spare.try_take(|| Some(42)), Some(42));
        for _ in 0..64 {
            assert_eq!(spare.try_take(|| None), None);
        }
        unblock.send(()).unwrap();
        // Place a finished spare in the actual reply slot and apply the
        // same preference check without relying on a worker race.
        let (publish, prepared) = sync_channel(1);
        publish.try_send(Some(1)).unwrap();
        let (request, requests) = sync_channel(1);
        let ready_spare = Spare {
            request: Some(request),
            ready: Mutex::new(prepared),
            worker: None,
        };
        assert_eq!(ready_spare.try_take(|| Some(42)), Some(42));
        assert_eq!(requests.try_recv(), Err(TryRecvError::Empty));
        assert_eq!(ready_spare.try_take(|| None), Some(1));
        assert_eq!(requests.try_recv(), Ok(()));
        let limit = std::time::Instant::now() + WAIT;
        loop {
            if let Some(prepared) = spare.try_take(|| None) {
                assert_eq!(prepared, 1);
                break;
            }
            assert!(std::time::Instant::now() < limit);
            thread::yield_now();
        }
        assert_eq!(starts.recv_timeout(WAIT).unwrap(), 2);
        assert_eq!(spare.try_take(|| None), None);
        unblock.send(()).unwrap();
        drop(spare);
        assert_eq!(starts.try_recv(), Err(TryRecvError::Disconnected));
    }
}
