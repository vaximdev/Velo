use super::*;
use crate::askwhy::Who;
use crate::shadow::{self, Shadow};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

const BYTES: usize = 64 * 1024;
const STRIDE: usize = 8;

struct Memory(usize);

impl Memory {
    fn new() -> Self {
        const MEM_WRITE_WATCH: u32 = 0x0020_0000;
        // SAFETY: the test owns this allocation until Drop.
        let pointer = unsafe {
            VirtualAlloc(
                ptr::null(),
                BYTES,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        };
        assert!(!pointer.is_null());
        let memory = Self(pointer as usize);
        shadow::register(memory.0, memory.0 as u64, BYTES as u64);
        memory
    }

    fn shadow(&self) -> Arc<Shadow> {
        shadow::find(self.0 as u64, BYTES as u64).expect("copy of private registered memory")
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        shadow::unregister(self.0, self.0 as u64);
        // SAFETY: all submitted lists have finished and this allocation is ours.
        assert_ne!(unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) }, 0);
    }
}

fn refresh(host_list: &HostList, shadow: &Arc<Shadow>, begin: usize, total: usize) {
    for index in 0..total {
        host_list.defer_refresh(
            shadow,
            begin + index * STRIDE,
            STRIDE,
            Ask::sized(Who::HeapViews, STRIDE as u64),
        );
    }
}

fn watch_ranges(runs: &[&HostList], planned: &FastMap<usize, Planned>) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    collect_watch_ranges(runs, planned, &mut FastMap::default(), &mut spans);
    spans.sort_unstable();
    spans
}

#[test]
#[ignore = "requires a D3D12 device with enhanced barriers"]
fn clean_small_heavy_and_grouped_watch_ranges_match_the_legacy_scan() {
    let host = host().expect("D3D12 host");
    let memory = Memory::new();
    let this_memory = Memory::new();
    let sa = memory.shadow();
    let sb = this_memory.shadow();
    let lists: Vec<_> = (0..5)
        .map(|_| host.new_list().expect("open list"))
        .collect();
    let [clean, small, heavy, suffix, sparse] = lists.as_slice() else {
        unreachable!()
    };
    for _ in 0..CLOSE_REFRESH_MIN_STEPS * 2 {
        // Enough non-refresh steps to exercise the clean path on a large recording.
        clean.defer_host(|| {});
        sparse.defer_host(|| {});
    }
    refresh(small, &sa, memory.0, 1);
    refresh(sparse, &sa, memory.0, 1);
    refresh(heavy, &sa, memory.0, CLOSE_REFRESH_MIN_STEPS * 2);
    refresh(heavy, &sb, this_memory.0, CLOSE_REFRESH_MIN_STEPS * 2);
    refresh(
        suffix,
        &sa,
        memory.0 + CLOSE_REFRESH_MIN_STEPS * STRIDE,
        CLOSE_REFRESH_MIN_STEPS * 2,
    );
    crate::perf_flags::with_forced("VELO_HOST_OFFLOCK_PREP", true, || {
        for list in &lists {
            list.close();
        }
    });
    assert!(
        small.deferred().refresh_prep.is_none(),
        "short recordings must not allocate RefreshPrep"
    );
    {
        let deferred = clean.deferred();
        let prep = deferred.refresh_prep.as_ref().unwrap();
        assert_eq!(prep.closed_len, Some(CLOSE_REFRESH_MIN_STEPS * 2));
        assert!(prep.spans.is_empty());
        assert_eq!(prep.spans.capacity(), 0);
    }
    assert_eq!(
        heavy.deferred().refresh_prep.as_ref().unwrap().spans.len(),
        2
    );
    assert_eq!(
        sparse.deferred().refresh_prep.as_ref().unwrap().spans.len(),
        1
    );
    let extra = memory.0 + CLOSE_REFRESH_MIN_STEPS * 4 * STRIDE;
    let planned = [(
        0,
        Planned::Refresh(vec![(sa.clone(), extra, extra + STRIDE)]),
    )]
    .into_iter()
    .collect();
    let cases: [&[&HostList]; 7] = [
        &[clean],
        &[small],
        &[heavy],
        &[suffix],
        &[clean, small, heavy],
        &[heavy, suffix],
        &[sparse],
    ];
    let optimized: Vec<_> = cases
        .iter()
        .map(|runs| {
            (
                watch_ranges(runs, &FastMap::default()),
                watch_ranges(runs, &planned),
            )
        })
        .collect();
    assert!(optimized[0].0.is_empty());
    assert_eq!(optimized[1].0, [(memory.0, memory.0 + STRIDE)]);
    assert_eq!(optimized[5].0.len(), 2);
    assert_eq!(optimized[6].0, optimized[1].0);
    for list in &lists {
        list.deferred().refresh_prep = None;
    }
    for (runs, (ordinary, with_planned)) in cases.into_iter().zip(optimized) {
        assert_eq!(ordinary, watch_ranges(runs, &FastMap::default()));
        assert_eq!(with_planned, watch_ranges(runs, &planned));
    }
}

#[test]
#[ignore = "requires a D3D12 device with enhanced barriers"]
fn close_execute_reset_reuses_spans_and_reads_intervening_guest_writes() {
    velo_core::logging::init();
    let host = host().expect("D3D12 host");
    assert!(
        !d3d12_debug_on() || host.debug_layer(),
        "requested D3D12 debug layer"
    );
    let memory = Memory::new();
    let initial = memory.shadow();
    let list = host.new_list().expect("open list");
    let output = host
        .read_back_buffer(Pool::Bind, STRIDE as u64)
        .expect("readback");
    let mut capacity = 0;
    let mut digest = blake3::Hasher::new();

    for value in 1u8..=128 {
        let begin = memory.0;
        refresh(&list, &initial, begin, CLOSE_REFRESH_MIN_STEPS * 2);
        list.mark_work();
        // SAFETY: the open list copies from a retained buffer into a live readback.
        unsafe {
            list.list.CopyBufferRegion(
                &output,
                0,
                &initial.buffer,
                initial.buffer_offset(begin as u64),
                STRIDE as u64,
            );
        }
        list.close();
        if let Some(prep) = &list.deferred().refresh_prep {
            assert_eq!(prep.closed_len, Some(CLOSE_REFRESH_MIN_STEPS * 2));
            assert_eq!(prep.spans.len(), 1);
            if value == 1 {
                capacity = prep.spans.capacity();
            } else {
                assert_eq!(prep.spans.capacity(), capacity);
            }
        }

        let replaced = std::thread::spawn(move || {
            if value == 2 {
                shadow::unregister(begin, begin as u64);
                shadow::register(begin, begin as u64, BYTES as u64);
            }
            // SAFETY: the test owns this allocation and has not submitted the list.
            unsafe { (begin as *mut u8).write_bytes(value, STRIDE) };
            shadow::find(begin as u64, BYTES as u64).expect("current copy")
        })
        .join()
        .expect("guest writer");
        if value >= 2 {
            assert!(!Arc::ptr_eq(&initial, &replaced));
        }

        if value == 2 {
            list.defer_host(|| {});
            assert_eq!(
                watch_ranges(&[&list], &FastMap::default()),
                [(begin, begin + CLOSE_REFRESH_MIN_STEPS * 2 * STRIDE)]
            );
        }

        if value == 3 {
            // Appending CPU refresh work does not reopen the D3D12 list.
            // Its changed recording generation must use the live scan.
            let finish = begin + BYTES - STRIDE;
            refresh(&list, &initial, finish, 1);
            assert_eq!(
                watch_ranges(&[&list], &FastMap::default()),
                [(begin, begin + BYTES)]
            );
        }
        host.execute(&[&list]);
        let mut pointer = ptr::null_mut();
        // SAFETY: synchronous submission completed the readback.
        unsafe {
            output.Map(0, None, Some(&mut pointer)).expect("map output");
            let raw_bytes = std::slice::from_raw_parts(pointer.cast::<u8>(), STRIDE);
            assert_eq!(raw_bytes, &[value; STRIDE]);
            digest.update(raw_bytes);
            let stored = D3D12_RANGE::default();
            output.Unmap(0, Some(&stored));
        }
        list.reset();
        if let Some(prep) = &list.deferred().refresh_prep {
            assert!(prep.closed_len.is_none());
            assert!(prep.spans.is_empty());
            assert_eq!(prep.spans.capacity(), capacity);
        }
    }
    list.close();
    // SAFETY: this is a query on the live test device.
    unsafe { host.device.GetDeviceRemovedReason() }.expect("device removed after the replay");
    assert_eq!(host.log_messages(), None, "D3D12 debug layer error");
    velo_core::logging::flush(velo_core::logging::FLUSH_LIMIT);
    println!(
        "off-lock host replay: frames=128 debug_layer={} blake3={}",
        host.debug_layer(),
        digest.finalize()
    );
}

#[test]
fn refresh_prep_unit_covers_short_clean_and_stale_fallback_without_device() {
    let mut prep = RefreshPrep::default();
    let short: Vec<Step> = (0..CLOSE_REFRESH_MIN_STEPS - 1)
        .map(|_| Step::Host(Box::new(|| {})))
        .collect();
    prep.close(&short);
    assert!(prep.closed_len.is_none());

    let clean: Vec<Step> = (0..CLOSE_REFRESH_MIN_STEPS * 2)
        .map(|_| Step::Host(Box::new(|| {})))
        .collect();
    prep.close(&clean);
    assert_eq!(prep.closed_len, Some(clean.len()));
    assert!(prep.spans.is_empty());

    let mut spans = FastMap::default();
    let mut ranges = Vec::new();
    assert!(collect_list_prep_spans(
        &prep,
        &clean,
        true,
        &mut spans,
        &mut ranges
    ));
    assert!(ranges.is_empty());
    assert!(spans.is_empty());

    // Shrunk slice falls back cleanly so caller rescans live steps.
    assert!(!collect_list_prep_spans(
        &prep,
        &short,
        true,
        &mut spans,
        &mut ranges
    ));

    prep.clear();
    assert!(prep.closed_len.is_none());
    assert!(prep.spans.is_empty());
}
