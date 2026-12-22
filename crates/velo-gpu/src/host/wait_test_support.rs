use crate::fence::FenceRef;
use crate::object::This;
use crate::queue::Written;
use std::sync::mpsc::{Sender, channel};
use std::thread;
use std::time::Duration;

use super::*;

pub(crate) struct QueueGate(ID3D12Fence, Sender<()>);

impl QueueGate {
    pub(crate) fn new(host: &Host, queue: usize, timeout: Duration) -> Self {
        let fence: ID3D12Fence =
            unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        unsafe { host.queues[queue].Wait(&fence, 1) }.unwrap();
        let (cancel, stopped) = channel();
        let watchdog_fence = fence.clone();
        // Keep a synchronous submission from hanging the suite if it
        // incorrectly waits for this queue before the test can resume it.
        thread::spawn(move || {
            if stopped.recv_timeout(timeout).is_err() {
                let _ = unsafe { watchdog_fence.Signal(1) };
            }
        });
        Self(fence, cancel)
    }

    pub(crate) fn is_closed(&self) -> bool {
        unsafe { self.0.GetCompletedValue() == 0 }
    }
}

impl Drop for QueueGate {
    fn drop(&mut self) {
        let result = unsafe { self.0.Signal(1) };
        let _ = self.1.send(());
        if !thread::panicking() {
            result.expect("release the host queue gate");
        }
    }
}

#[derive(Debug)]
pub(crate) struct QueueState {
    pub signalled: u64,
    pub completed: u64,
    pub waited_for_other: u64,
}

pub(crate) fn queue_state(host: &Host, queue: usize) -> QueueState {
    QueueState {
        signalled: host.signalled[queue].load(Ordering::Acquire),
        completed: unsafe { host.fences[queue].GetCompletedValue() },
        waited_for_other: host
            .waited
            .lock()
            .unwrap_or_else(|error| error.into_inner())[queue],
    }
}

/// A private line for testing the same lookup without a device or relay.
pub(crate) fn signal_marks(
    fence: This,
    mark: u64,
    submitted: u64,
    earlier: Option<(Written, bool)>,
) -> Option<[u64; 2]> {
    let mut text_line = Line::default();
    if let Some((subject, landing)) = earlier {
        text_line.line.push(Late::Write(8, subject, 8, 0, None));
        if landing {
            text_line.take_for_landing(1);
        }
    }
    text_line
        .line
        .push(Late::Signal(FenceRef::retain(fence), 5, [0, mark]));
    fence_marks(&mut text_line, fence, 5, [0, submitted], &mut None)
}

/// One submitted flight with a separate group mark for its stores.
pub(crate) fn write_marks(fence: This, writes: &[(usize, Written, usize)]) -> Option<[u64; 2]> {
    let mut text_line = Line::default();
    text_line.line.push(test_flight(1, 12));
    for &(location, subject, raw_bytes) in writes {
        text_line
            .line
            .push(Late::Write(location, subject, raw_bytes, 9, None));
    }
    fence_marks(&mut text_line, fence, 5, [0, 12], &mut None)
}

fn test_flight(queue: usize, fence: u64) -> Late {
    Late::Run(Box::new(Flight {
        number: 1,
        queue,
        fence,
        t4_fence: 0,
        lists: Vec::new(),
        order: Vec::new(),
        card: None,
        back: Vec::new(),
        closed: Vec::new(),
        backs: Vec::new(),
        touch: None,
        layers: Vec::new(),
        sent_at: Default::default(),
    }))
}

/// The second flight cannot precede a mark on the first queue, but the
/// consumer might inherit a dependency on the second queue as well.
pub(crate) fn signal_after_foreign_store(
    fence: This,
    landing: bool,
    store_address: usize,
    marks: [u64; 2],
) -> (Option<[u64; 2]>, Option<FenceFallback>) {
    let mut text_line = Line::default();
    text_line.line.push(test_flight(1, 9));
    text_line.line.push(test_flight(0, 7));
    text_line
        .line
        .push(Late::Write(store_address, Written::Value(3), 8, 7, None));
    if landing {
        text_line.take_for_landing(3);
    }
    text_line
        .line
        .push(Late::Signal(FenceRef::retain(fence), 5, marks));
    let mut fallback = None;
    let prepared = fence_marks(&mut text_line, fence, 5, [7, 9], &mut fallback);
    (prepared, fallback)
}

pub(crate) fn adapter_name(host: &Host) -> String {
    let adapter = host
        .adapter
        .as_ref()
        .expect("identify the test's D3D12 adapter");
    let description = unsafe { adapter.GetDesc1() }.expect("describe the test's D3D12 adapter");
    String::from_utf16_lossy(&description.Description)
        .trim_end_matches('\0')
        .to_owned()
}
