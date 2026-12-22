use super::*;
use crate::{barriers, copyback, hostmem::Pool, regions, shadow, wcheap};
use std::array;
use std::ops::Range;
use std::ptr;
use std::slice;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1,
    IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

const SIZE: usize = 64 * 1024;
const TAIL: usize = SIZE - 4;
const HEADWORD: [u8; 4] = 0x1122_3344u32.to_le_bytes();
const TAILWORD: [u8; 4] = 0x5566_7788u32.to_le_bytes();

struct Guest(*mut [u8]);

impl Guest {
    fn new() -> Self {
        let guest = Self(Box::into_raw(vec![0; SIZE].into_boxed_slice()));
        // Model the coherent heap's reservation without marking the simulated
        // heap as permanently committed memory in the process-wide copier.
        regions::reserved(guest.address(), SIZE, 0x2000, 0x183, 0x22004, false);
        guest
    }

    fn pointer(&self) -> *mut u8 {
        self.0.cast()
    }

    fn address(&self) -> usize {
        self.pointer() as usize
    }

    fn fill(&mut self, span: Range<usize>, value: u8) {
        assert!(span.start <= span.end && span.end <= SIZE);
        // SAFETY: this fixture owns SIZE bytes and all guest access is
        // performed on this thread through the original pointer.
        unsafe {
            self.pointer()
                .add(span.start)
                .write_bytes(value, span.len())
        };
    }

    fn create(&self) -> Arc<Shadow> {
        let address = self.address();
        wcheap::creating(0x80, 0x10, true, false);
        shadow::register(1, address as u64, SIZE as u64);
        wcheap::create_ended(true);
        let shadow =
            shadow::find(address as u64, SIZE as u64).expect("GPU copy of the guest object");
        assert!(
            shadow.readback().is_some(),
            "guest buffer must be a readback object"
        );
        shadow
    }

    fn release(&self) {
        wcheap::released(self.address(), 2);
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.release();
        // SAFETY: self owns the original Box allocation until drop.
        drop(unsafe { Box::from_raw(self.0) });
    }
}

fn adapter_and_queue(host: &Host) -> ID3D12CommandQueue {
    // SAFETY: plain queries and creation on the live D3D12 device.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByLuid(host.device.GetAdapterLuid())
            .unwrap();
        let descriptor = adapter.GetDesc1().unwrap();
        assert_eq!(
            descriptor.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32,
            0,
            "the D3D12 adapter must be hardware"
        );
        let name = String::from_utf16_lossy(&descriptor.Description);
        eprintln!("D3D12 adapter: {}", name.trim_end_matches('\0'));
        host.device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .unwrap()
    }
}

fn upload(host: &Host, raw_bytes: &[u8]) -> ID3D12Resource {
    let (buffer, payload) = host
        .upload_buffer(Pool::Upload, raw_bytes.len() as u64)
        .expect("upload buffer");
    // SAFETY: the upload buffer is mapped and has bytes.len() bytes.
    unsafe {
        ptr::copy_nonoverlapping(raw_bytes.as_ptr(), payload, raw_bytes.len());
        buffer.Unmap(0, None);
    }
    buffer
}

fn gpu_finished(host: &Host, queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    // SAFETY: all lists are closed; the caller holds the lists and their
    // resources through the wait. The fence and event stay live for the wait.
    unsafe {
        let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let event = CreateEventW(None, false, false, None).unwrap();
        queue.ExecuteCommandLists(lists);
        queue.Signal(&fence, 1).unwrap();
        fence.SetEventOnCompletion(1, event).unwrap();
        let result = WaitForSingleObject(event, 10_000);
        CloseHandle(event).unwrap();
        assert_eq!(result, WAIT_OBJECT_0, "GPU readback fence wait");
        assert_eq!(fence.GetCompletedValue(), 1);
        host.device.GetDeviceRemovedReason().unwrap();
    }
}

fn run_writes(
    host: &Host,
    queue: &ID3D12CommandQueue,
    shadow: &Arc<Shadow>,
    writes: &[&[(usize, usize)]],
    number: u64,
    after_gpu: impl FnOnce(),
) {
    // The test fixture initializes the GPU gap but declares only the
    // subsequent GPU writes as part of the production readback submission.
    let random_seed = upload(host, &[0x11; SIZE]);
    let initial = host.new_list().unwrap();
    // SAFETY: the open list and both buffers are live and hold SIZE bytes.
    unsafe {
        initial
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &random_seed, 0, SIZE as u64)
    };
    initial.close();
    gpu_finished(host, queue, &[Some(initial.list.cast().unwrap())]);

    let mut payload = [0x42; SIZE];
    payload[..4].copy_from_slice(&HEADWORD);
    payload[TAIL..].copy_from_slice(&TAILWORD);
    let source = upload(host, &payload);
    let begin = shadow.span().0;
    let lists: Vec<HostList> = writes
        .iter()
        .map(|spans| {
            let list = host.new_list().unwrap();
            for &(displacement, length) in *spans {
                // SAFETY: the list is open, both buffers live through the
                // submission, and the ranges lie inside the buffers.
                unsafe {
                    list.list.CopyBufferRegion(
                        &shadow.buffer,
                        displacement as u64,
                        &source,
                        displacement as u64,
                        length as u64,
                    )
                };
                shadow.gpu_writes(&list, begin + displacement as u64, length as u64);
                barriers::wait(&list, barriers::Wait::CopyAfter);
            }
            list.close();
            list
        })
        .collect();
    let runs: Vec<_> = lists.iter().collect();
    let behind = copyback::behind(host, &runs, number, &mut Vec::new()).expect("readback commands");
    let mut commands: Vec<_> = lists
        .iter()
        .map(|this_list| Some(this_list.list.cast().unwrap()))
        .collect();
    commands.push(Some(behind));
    gpu_finished(host, queue, &commands);
    after_gpu();
    lists.last().unwrap().land_readbacks_for_test();
}

const COUNTERS: [usize; 6] = [COPY_BYTES, LANDED_BYTES, BUFFERS, COPIES, LANDED, GONE];

fn counts() -> [u64; 6] {
    COUNTERS.map(|counter| EVER[counter].load(Relaxed))
}

fn check(
    case: &str,
    pointer: *const u8,
    raw_bytes: &[u8],
    earlier: [u64; 6],
    expected_delta: [u64; 6],
    errors: &mut Vec<String>,
) {
    // SAFETY: ptr is the original guest pointer, whose allocation still
    // holds SIZE bytes, and delivery has finished on this thread.
    let actual = unsafe { slice::from_raw_parts(pointer, SIZE) };
    let mismatch = actual
        .iter()
        .zip(raw_bytes)
        .position(|(actual, raw_byte)| actual != raw_byte);
    let later = counts();
    let actual_delta: [u64; 6] = array::from_fn(|i| later[i] - earlier[i]);
    eprintln!(
        "{case}: COPY_BYTES={}, LANDED_BYTES={}, BUFFERS={}, COPIES={}, LANDED={}, GONE={}, first differing byte={:?}",
        actual_delta[0],
        actual_delta[1],
        actual_delta[2],
        actual_delta[3],
        actual_delta[4],
        actual_delta[5],
        mismatch.map(|this_mismatch| (
            this_mismatch,
            actual[this_mismatch],
            raw_bytes[this_mismatch]
        )),
    );
    if mismatch.is_some() || actual_delta != expected_delta {
        errors.push(format!(
            "{case}: first differing byte {:?}; counters {:?}, expected {:?}",
            mismatch.map(|this_mismatch| (
                this_mismatch,
                actual[this_mismatch],
                raw_bytes[this_mismatch]
            )),
            actual_delta,
            expected_delta
        ));
    }
}

#[cfg(feature = "diagnostics")]
fn compare_full_object(
    host: &Host,
    queue: &ID3D12CommandQueue,
    readback: &Readback,
    pointer: *const u8,
    number: u64,
    equal: bool,
) {
    // SAFETY: the live guest object holds SIZE bytes and delivery happens on
    // this thread. Save its contents before recording the diagnostic work.
    let earlier = unsafe { slice::from_raw_parts(pointer, SIZE) }.to_vec();
    let counters = [
        VERIFY_COPIES,
        VERIFY_EQUAL,
        VERIFY_DIFFERENT,
        COPY_BYTES,
        LANDED_BYTES,
    ];
    let begin = counters.map(|counter| EVER[counter].load(Relaxed));
    locked(readback, true);
    let list = host.new_list().unwrap();
    list.close();
    let behind = copyback::behind(host, &[&list], number, &mut Vec::new())
        .expect("full-object diagnostic compare");
    gpu_finished(
        host,
        queue,
        &[Some(list.list.cast().unwrap()), Some(behind)],
    );
    list.land_readbacks_for_test();
    // SAFETY: as above, now after delivery, through the same guest pointer.
    assert_eq!(unsafe { slice::from_raw_parts(pointer, SIZE) }, earlier);
    let finish = counters.map(|counter| EVER[counter].load(Relaxed));
    let delta: [u64; 5] = array::from_fn(|i| finish[i] - begin[i]);
    eprintln!(
        "full-object diagnostic compare: equal={}, different={}, COPY_BYTES={}, LANDED_BYTES={}",
        delta[1], delta[2], delta[3], delta[4]
    );
    assert_eq!(delta, [1, u64::from(equal), u64::from(!equal), 0, 0]);
}

#[test]
#[ignore = "requires a hardware D3D12 adapter with enhanced barriers"]
fn readback_write_ranges_on_hardware() {
    let host = crate::host::host().expect("VELO D3D12 host");
    let queue = adapter_and_queue(host);
    let mut guest = Guest::new();
    let ptr = guest.pointer().cast_const();
    let mut errors = Vec::new();
    let gap_expected = {
        let mut raw_bytes = vec![0x7e; SIZE];
        raw_bytes[..4].copy_from_slice(&HEADWORD);
        raw_bytes[TAIL..].copy_from_slice(&TAILWORD);
        raw_bytes
    };

    const HEAD: (usize, usize) = (0, 4);
    const LAST: (usize, usize) = (TAIL, 4);
    let same_list = &[&[LAST, HEAD][..]][..];
    let two_lists = &[&[HEAD][..], &[LAST][..]][..];
    let joined = &[&[(4, 8), (0, 8)][..], &[(12, 4)][..]][..];
    let mut joined_expected = vec![0x7e; SIZE];
    joined_expected[..16].fill(0x42);
    joined_expected[..4].copy_from_slice(&HEADWORD);

    for (index, (name, writes, desired, cpu_range, raw_bytes)) in [
        (
            "disjoint writes in one list",
            same_list,
            &gap_expected,
            4..TAIL,
            8,
        ),
        (
            "disjoint writes across two lists",
            two_lists,
            &gap_expected,
            4..TAIL,
            8,
        ),
        (
            "overlapping and adjacent writes",
            joined,
            &joined_expected,
            16..SIZE,
            16,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        guest.fill(0..SIZE, 0);
        let shadow = guest.create();
        let rb = shadow.readback().unwrap();
        let sequence = rb.seq.load(Relaxed);
        let earlier = counts();
        let number = 2 * index as u64 + 1;
        run_writes(host, &queue, &shadow, writes, number, || {
            assert_eq!(rb.in_air.lock().unwrap().len(), 1);
            guest.fill(cpu_range, 0x7e)
        });
        check(
            name,
            ptr,
            desired,
            earlier,
            [raw_bytes, raw_bytes, 1, 1, 1, 0],
            &mut errors,
        );
        assert!(rb.in_air.lock().unwrap().is_empty());
        assert_eq!(rb.sent.load(Relaxed), 1);
        assert_eq!(rb.seq.load(Relaxed), sequence + 2);
        // SAFETY: delivery has ended and ptr still owns SIZE guest bytes.
        let landed = unsafe { slice::from_raw_parts(ptr, SIZE) };
        assert_eq!(
            *rb.hash.lock().unwrap(),
            Some(*blake3::hash(landed).as_bytes())
        );
        assert_eq!(rb.landed_sent.load(Relaxed), crate::frame::current() + 1);
        #[cfg(feature = "diagnostics")]
        if index < 2 {
            guest.fill(4..TAIL, 0x11);
            let equal = index == 0;
            if !equal {
                guest.fill(SIZE / 2..SIZE / 2 + 1, 0x7e);
            }
            compare_full_object(host, &queue, rb, ptr, number + 1, equal);
        }
        guest.release();
    }

    guest.fill(0..SIZE, 0);
    let previous = guest.create();
    let old_rb = previous.readback().unwrap();
    let earlier = counts();
    let sequence = old_rb.seq.load(Relaxed);
    let mut none = None;
    run_writes(host, &queue, &previous, same_list, 7, || {
        assert_eq!(old_rb.in_air.lock().unwrap().len(), 1);
        guest.release();
        guest.fill(0..SIZE, 0xa5);
        none = Some(guest.create());
    });
    let updated = none.unwrap();
    let new_rb = updated.readback().unwrap();
    assert_eq!(new_rb.start, old_rb.start);
    assert!(!Arc::ptr_eq(new_rb, old_rb));
    assert_eq!(new_rb.sent.load(Relaxed), 0);
    assert_eq!(new_rb.landed_sent.load(Relaxed), 0);
    assert!(old_rb.in_air.lock().unwrap().is_empty());
    assert_eq!(old_rb.sent.load(Relaxed), 1);
    assert_eq!(old_rb.landed_sent.load(Relaxed), 0);
    assert_eq!(old_rb.seq.load(Relaxed), sequence);
    check(
        "delayed delivery after reuse of the same guest address",
        ptr,
        &[0xa5; SIZE],
        earlier,
        [8, 0, 1, 1, 0, 1],
        &mut errors,
    );
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

fn test_readback(buffer: &[u8]) -> Arc<Readback> {
    let rb = Arc::new(Readback {
        start: buffer.as_ptr() as usize,
        len: buffer.len(),
        #[cfg(feature = "diagnostics")]
        coherent: true,
        alive: Mutex::new(true),
        #[cfg(feature = "diagnostics")]
        copy: Mutex::new(Weak::new()),
        buffers: Mutex::default(),
        in_air: Mutex::default(),
        landed_sent: AtomicU64::new(0),
        sent: AtomicU64::new(0),
        seq: AtomicU64::new(0),
        hash: Mutex::new(Some(*blake3::hash(buffer).as_bytes())),
        #[cfg(feature = "diagnostics")]
        landings: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        reads: [const { AtomicU64::new(0) }; FOUND],
        #[cfg(feature = "diagnostics")]
        cpu_writes: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        verify: Mutex::new(None),
        #[cfg(feature = "diagnostics")]
        verified: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        checked: AtomicU64::new(0),
        #[cfg(feature = "diagnostics")]
        said: AtomicBool::new(false),
    });
    rb
}

#[test]
fn seqlock_detects_cpu_write_and_rejects_mid_check_landing() {
    let mut buffer = vec![0x11u8; 4096];
    let rb = test_readback(&buffer);

    // Matching contents -> Equal.
    let hash_initial = *blake3::hash(&buffer).as_bytes();
    assert_eq!(
        rb.compare_seqlocked(|| Some(*blake3::hash(&buffer).as_bytes())),
        Compared::Equal(hash_initial, 0)
    );

    // While a landing is in progress (odd seq) -> NotJudged.
    rb.begin_land();
    assert_eq!(
        rb.compare_seqlocked(|| Some(*blake3::hash(&buffer).as_bytes())),
        Compared::NotJudged
    );
    buffer.fill(0x22);
    let hash_22 = *blake3::hash(&buffer).as_bytes();
    rb.finish_land(Some(hash_22));
    assert_eq!(
        rb.compare_seqlocked(|| Some(*blake3::hash(&buffer).as_bytes())),
        Compared::Equal(hash_22, 2)
    );

    // A concurrent landing completing between `sample()` and `rb.hash.lock()`
    // must be reported as NotJudged rather than a false CPU write.
    let mut next_buffer = vec![0x33u8; 4096];
    let hash_33 = *blake3::hash(&next_buffer).as_bytes();
    let resource = rb.compare_seqlocked(|| {
        let sampled = *blake3::hash(&buffer).as_bytes();
        rb.begin_land();
        rb.finish_land(Some(hash_33));
        Some(sampled)
    });
    assert_eq!(resource, Compared::NotJudged);

    // Genuine CPU write after landing -> Different.
    next_buffer[0] ^= 0xFF;
    let hash_cpu = *blake3::hash(&next_buffer).as_bytes();
    assert_eq!(
        rb.compare_seqlocked(|| Some(hash_cpu)),
        Compared::Different {
            now: hash_cpu,
            seq: 4,
            had_hash: true
        }
    );
}

#[test]
fn seqlock_concurrent_land_and_upload_never_produce_false_different() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    const LEN: usize = 256;
    let storage: Arc<Vec<std::sync::atomic::AtomicU8>> = Arc::new(
        (0..LEN)
            .map(|_| std::sync::atomic::AtomicU8::new(0))
            .collect(),
    );
    let initial = vec![0u8; LEN];
    let rb = test_readback(&initial);
    let finished = Arc::new(AtomicBool::new(false));
    let equal_count = Arc::new(AtomicUsize::new(0));
    let not_judged_count = Arc::new(AtomicUsize::new(0));
    let false_difference_count = Arc::new(AtomicUsize::new(0));

    let readers: Vec<_> = (0..2)
        .map(|_| {
            let storage = storage.clone();
            let rb = rb.clone();
            let finished = finished.clone();
            let equal_count = equal_count.clone();
            let not_judged_count = not_judged_count.clone();
            let false_difference_count = false_difference_count.clone();
            std::thread::spawn(move || {
                let mut local = [0u8; LEN];
                while !finished.load(Ordering::Acquire) {
                    let outcome = rb.compare_seqlocked(|| {
                        for (target, source) in local.iter_mut().zip(storage.iter()) {
                            *target = source.load(Relaxed);
                        }
                        Some(*blake3::hash(&local).as_bytes())
                    });
                    match outcome {
                        Compared::Equal(_, _) => {
                            equal_count.fetch_add(1, Relaxed);
                        }
                        Compared::NotJudged => {
                            not_judged_count.fetch_add(1, Relaxed);
                        }
                        Compared::Different { .. } => {
                            false_difference_count.fetch_add(1, Relaxed);
                        }
                    }
                }
            })
        })
        .collect();

    let mut scratch = [0u8; LEN];
    for step in 1u32..=20_000 {
        let byte = (step & 0xFF) as u8;
        scratch.fill(byte);
        let digest = *blake3::hash(&scratch).as_bytes();
        rb.begin_land();
        for target in storage.iter() {
            target.store(byte, Relaxed);
        }
        rb.finish_land(Some(digest));
        if step % 16 == 0 {
            rb.finish_upload(digest);
        }
    }

    // The writer can starve the readers, so an Equal while it runs is not
    // guaranteed. It has stopped with the hash of the bytes it left
    // published, so every compare from here on is uncontested and must be
    // Equal: wait, bounded, for one before stopping the readers.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while equal_count.load(Relaxed) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    finished.store(true, Ordering::Release);
    for reader in readers {
        reader.join().unwrap();
    }

    assert_eq!(
        false_difference_count.load(Relaxed),
        0,
        "concurrent landings/uploads must never cause false CPU-write detections (equal={}, not_judged={})",
        equal_count.load(Relaxed),
        not_judged_count.load(Relaxed)
    );
    assert!(
        equal_count.load(Relaxed) > 0,
        "readers must judge an uncontested compare Equal (not_judged={})",
        not_judged_count.load(Relaxed)
    );
}
