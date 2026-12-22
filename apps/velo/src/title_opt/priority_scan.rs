//! Native priority scan for the retail scheduler at `0x4d9d9f0`.

use std::slice;
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use velo_loader::DetourError;
use velo_pe::ImageInfo;
use velo_recomp::bridge;

const SCAN_RVA: usize = 0x04d9_d9f0;
const CODE_LEN: usize = 0xb1;
const CODE_HASH: &str = "5fd5946abf7dbcfac8fa8852f32a30c7d95d1f8e935c24c7063a1118203da160";
const ENTRY_LEN: usize = 16;
const RING_SIZE: usize = 2048;
const QUEUE_SIZE: usize = 8 + RING_SIZE * (size_of::<u32>() + size_of::<u64>());
const VALUE_OFFSET: usize = 8 + RING_SIZE * size_of::<u32>();

/// The signed top priority and the queue array come from the verified guest
/// scheduler. Each queue owns two cursors, one sequence and one value per
/// slot. The producer publishes the value before the sequence; the winner
/// of the read-cursor CAS returns the value before releasing the slot.
unsafe extern "win64" fn scan(scheduler: *mut u8) -> u64 {
    // SAFETY: the guest passes an aligned scheduler with queues through top.
    // The array stays live for the duration of the call. All concurrently
    // accessed queue words are naturally aligned and use matching x64 widths.
    unsafe {
        let top = AtomicI32::from_ptr(scheduler.add(0x18).cast()).load(Ordering::Relaxed);
        if top < 0 {
            return 0;
        }
        let queues = AtomicPtr::<u8>::from_ptr(scheduler.add(8).cast());
        for priority in (0..=top as usize).rev() {
            let displacement = priority * QUEUE_SIZE;
            let queue = queues.load(Ordering::Relaxed).add(displacement);
            let write = AtomicU32::from_ptr(queue.cast());
            let read = AtomicU32::from_ptr(queue.add(4).cast());
            if write.load(Ordering::Acquire) == read.load(Ordering::Relaxed) {
                continue;
            }

            // The retail entry reloads the array pointer before dequeueing.
            let queue = queues.load(Ordering::Relaxed).add(displacement);
            let read = AtomicU32::from_ptr(queue.add(4).cast());
            let mut cursor = read.load(Ordering::Relaxed);
            loop {
                let index = cursor as usize & (RING_SIZE - 1);
                let slot = AtomicU32::from_ptr(queue.add(8 + index * size_of::<u32>()).cast());
                let sequence = slot.load(Ordering::Acquire);
                let following = cursor.wrapping_add(1);
                if sequence == following {
                    match read.compare_exchange(
                        cursor,
                        following,
                        Ordering::SeqCst,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            let value = AtomicU64::from_ptr(
                                queue.add(VALUE_OFFSET + index * size_of::<u64>()).cast(),
                            )
                            .load(Ordering::Relaxed);
                            slot.store(cursor.wrapping_add(RING_SIZE as u32), Ordering::Release);
                            if value != 0 {
                                return value;
                            }
                            break;
                        }
                        Err(actual) => {
                            #[cfg(test)]
                            CAS_RETRIES.fetch_add(1, Ordering::Relaxed);
                            cursor = actual;
                        }
                    }
                } else if (sequence.wrapping_sub(following) as i32) < 0 {
                    break;
                } else {
                    #[cfg(test)]
                    AHEAD_RETRIES.fetch_add(1, Ordering::Relaxed);
                    cursor = read.load(Ordering::Relaxed);
                }
            }
        }
    }
    0
}

#[cfg(test)]
static CAS_RETRIES: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
static AHEAD_RETRIES: AtomicU64 = AtomicU64::new(0);

fn code_matches(code: &[u8]) -> bool {
    code.len() == CODE_LEN && blake3::hash(code).to_hex().as_str() == CODE_HASH
}

pub(super) fn install(base: usize, image_details: &ImageInfo) {
    if bridge::recomp_owns(SCAN_RVA) {
        tracing::info!("priority scan skipped: owned by surgical recomp [sync]");
        return;
    }
    let finish = SCAN_RVA + CODE_LEN;
    let mapped_code = finish <= image_details.size_of_image as usize
        && image_details.sections.iter().any(|section| {
            let begin = section.rva as usize;
            section.characteristics & 0x2000_0000 != 0
                && begin <= SCAN_RVA
                && finish - begin <= (section.virtual_size.min(section.file_size) as usize)
        });
    if !mapped_code {
        tracing::warn!("priority scan skipped: missing executable image range");
        return;
    }
    // SAFETY: the caller verified the retail file hash and owns the mapped
    // image before any title threads start. The range is in executable code.
    let target = base + SCAN_RVA;
    let code = unsafe { slice::from_raw_parts(target as *const u8, CODE_LEN) };
    if !code_matches(code) {
        tracing::warn!("priority scan skipped: scan or helper bytes differ");
        return;
    }
    let initial: [u8; ENTRY_LEN] = code[..ENTRY_LEN].try_into().unwrap();
    // SAFETY: the verified image is not running yet.
    match unsafe { replace(target, &initial) } {
        Ok(()) => tracing::info!("native priority scan installed (VELO_FAST_SCAN_4D9D9F0=1)"),
        Err(err) => tracing::warn!("priority scan skipped: {err}"),
    }
}

/// Redirects a verified retail entry before it starts executing.
unsafe fn replace(target: usize, initial: &[u8; ENTRY_LEN]) -> Result<(), DetourError> {
    // jmp [rip+0], the native Win64 entry address, and two padding bytes.
    // The displaced range consists of complete instructions and is never run.
    let mut jump = [0x90; ENTRY_LEN];
    jump[..6].copy_from_slice(&[0xff, 0x25, 0, 0, 0, 0]);
    jump[6..14].copy_from_slice(&(scan as *const () as u64).to_le_bytes());
    unsafe { velo_loader::patch(target, initial, &jump) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint;
    use std::mem;
    use std::thread;
    use std::{ffi::c_void, ptr::null};
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    type Scan = unsafe extern "win64" fn(*mut u8) -> u64;

    struct RetailCode(*mut c_void);

    impl RetailCode {
        fn new(code: &[u8]) -> Self {
            // SAFETY: private page; the scan and both of its relative call
            // targets are copied together and I-cache is synced before use.
            unsafe {
                let page =
                    VirtualAlloc(null(), code.len(), MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
                assert!(!page.is_null());
                let page = Self(page);
                std::ptr::copy_nonoverlapping(code.as_ptr(), page.0.cast(), code.len());
                let mut previous = 0;
                assert_ne!(
                    VirtualProtect(page.0, code.len(), PAGE_EXECUTE_READ, &mut previous),
                    0
                );
                assert_ne!(
                    FlushInstructionCache(GetCurrentProcess(), page.0, code.len()),
                    0
                );
                page
            }
        }

        fn scan(&self) -> Scan {
            // SAFETY: this page starts with verified Win64 code for this ABI.
            unsafe { mem::transmute(self.0) }
        }
    }

    impl Drop for RetailCode {
        fn drop(&mut self) {
            // SAFETY: the private allocation has no outstanding callers.
            unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
        }
    }

    #[repr(C)]
    struct Scheduler {
        unused: u64,
        queues: *mut u64,
        unused2: u64,
        top: i32,
    }

    #[test]
    #[ignore = "requires VELO_PRIORITY_SCAN_TEST_IMAGE pointing at the retail image"]
    fn priority_scan_matches_retail() {
        let file_path =
            std::env::var_os("VELO_PRIORITY_SCAN_TEST_IMAGE").expect("retail image path");
        let picture = std::fs::read(file_path).expect("read retail image");
        assert_eq!(
            blake3::hash(&picture).to_hex().as_str(),
            super::super::TITLE_IMAGE_BLAKE3
        );
        let details = velo_pe::ImageInfo::parse(&picture).unwrap();
        let section = details
            .sections
            .iter()
            .find(|this_section| {
                this_section.rva as usize <= SCAN_RVA
                    && SCAN_RVA + CODE_LEN <= (this_section.rva + this_section.file_size) as usize
            })
            .unwrap();
        let location = section.file_offset as usize + SCAN_RVA - section.rva as usize;
        let code = &picture[location..location + CODE_LEN];
        assert!(code_matches(code));
        let mut bad = code.to_vec();
        bad[0x60] ^= 1;
        assert!(!code_matches(&bad));
        let retail = RetailCode::new(code);
        let patched = RetailCode::new(code);
        // SAFETY: the copied entry has been verified and is not executing.
        unsafe { replace(patched.0 as usize, code[..ENTRY_LEN].try_into().unwrap()).unwrap() };

        const QUEUES: usize = 16;
        let mut want = vec![0u64; QUEUES * QUEUE_SIZE / 8];
        let mut got = want.clone();
        let mut random_seed = 0x4d9d_9f00_3261_fd0u64;
        let mut random = || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };
        const CASES: usize = 12_000;
        let mut consumed = 0;
        let mut empty = 0;
        for case in 0..CASES {
            want.fill(0);
            let top = (random() % (QUEUES as u64 + 4)) as i32 - 4;
            for (priority, queue) in want.chunks_exact_mut(QUEUE_SIZE / 8).enumerate() {
                let cursor = match (case + priority) % 7 {
                    0 => u32::MAX,
                    1 => i32::MAX as u32,
                    2 => i32::MIN as u32,
                    3 => RING_SIZE as u32 - 1,
                    _ => random() as u32,
                };
                let chosen_mode = random() % 5;
                let stored = cursor.wrapping_add(match chosen_mode {
                    0 => 0,
                    2 => 2,
                    _ => 1,
                });
                queue[0] = u64::from(stored) | (u64::from(cursor) << 32);
                let sequence = if chosen_mode == 1 {
                    cursor.wrapping_sub(11)
                } else {
                    cursor.wrapping_add(1)
                };
                publish_fixture(
                    queue,
                    cursor,
                    sequence,
                    if chosen_mode == 2 { 0 } else { random() },
                );
                if chosen_mode == 2 {
                    // A second ready entry must stay queued when the first
                    // is zero and the scan descends to the lower priority.
                    publish_fixture(queue, cursor.wrapping_add(1), stored, random() | 1);
                }
            }
            got.copy_from_slice(&want);
            let mut want_argument = Scheduler {
                unused: 0,
                queues: want.as_mut_ptr(),
                unused2: 0,
                top,
            };
            let mut got_argument = Scheduler {
                queues: got.as_mut_ptr(),
                ..want_argument
            };
            // SAFETY: both arguments point to independent, aligned scheduler
            // fixtures with valid cursor and slot storage at every priority.
            let (expected, actual) = unsafe {
                (
                    retail.scan()((&raw mut want_argument).cast()),
                    patched.scan()((&raw mut got_argument).cast()),
                )
            };
            assert_eq!(actual, expected, "return value at case {case}");
            assert!(want == got, "queue mutation at case {case}");
            consumed += usize::from(actual != 0);
            empty += usize::from(actual == 0);
        }
        assert!(consumed > 1000 && empty > 1000);
        let retail_state = concurrent_ring(retail.scan());
        let native_state = concurrent_ring(patched.scan());
        assert!(
            retail_state == native_state,
            "final ring state differs under contention"
        );
        let cas_retries = CAS_RETRIES.load(Ordering::Relaxed);
        let ahead_retries = AHEAD_RETRIES.load(Ordering::Relaxed);
        assert!(
            cas_retries > 0 && ahead_retries > 0,
            "queue retry paths were not exercised"
        );
        println!(
            "concurrent retail/native cases: 65536 queue entries per arm, CAS retries={cas_retries}, ahead retries={ahead_retries}, mismatches=0"
        );
        println!(
            "priority_scan retail parity cases={CASES} consumed={consumed} empty={empty} mismatches=0"
        );
    }

    fn publish_fixture(queue: &mut [u64], cursor: u32, sequence: u32, value: u64) {
        let i = cursor as usize & (RING_SIZE - 1);
        queue[1 + i / 2] |= u64::from(sequence) << ((i % 2) * 32);
        queue[VALUE_OFFSET / 8 + i] = value;
    }

    fn concurrent_ring(scan: Scan) -> Vec<u64> {
        use std::sync::Barrier;
        use std::time::{Duration, Instant};

        const ITEMS: u64 = 65_536;
        const FIRST: u32 = u32::MAX - 617;
        let mut buffer = vec![0u64; QUEUE_SIZE / 8];
        buffer[0] = u64::from(FIRST) | (u64::from(FIRST) << 32);
        for this_index in 0..RING_SIZE {
            let cursor = FIRST.wrapping_add(this_index as u32);
            publish_fixture(&mut buffer, cursor, cursor, 0);
        }
        let base = buffer.as_mut_ptr() as usize;
        let left = AtomicU64::new(ITEMS);
        let consumed = (0..ITEMS).map(|_| AtomicU32::new(0)).collect::<Vec<_>>();
        let deadline = Instant::now() + Duration::from_secs(20);
        let begin = Barrier::new(5);
        thread::scope(|scope| {
            for _ in 0..4 {
                let (begin, consumed, left) = (&begin, &consumed, &left);
                scope.spawn(move || {
                    let mut scheduler = Scheduler {
                        unused: 0,
                        queues: base as *mut u64,
                        unused2: 0,
                        top: 0,
                    };
                    begin.wait();
                    while left.load(Ordering::Acquire) > 0 {
                        assert!(Instant::now() < deadline, "ring did not drain");
                        // SAFETY: the producer and consumers use the guest's
                        // atomic slot protocol and the allocation stays live.
                        let value = unsafe { scan((&raw mut scheduler).cast()) };
                        if value != 0 {
                            consumed[(value - 1) as usize].fetch_add(1, Ordering::Relaxed);
                            left.fetch_sub(1, Ordering::Release);
                        }
                    }
                });
            }
            begin.wait();
            let queue = base as *mut u8;
            // SAFETY: the producer owns the write counter and each slot's
            // value until it publishes the sequence. Consumers release the
            // slot before the producer uses it again.
            unsafe {
                let write = AtomicU32::from_ptr(queue.cast());
                for this_index in 0..ITEMS {
                    let cursor = FIRST.wrapping_add(this_index as u32);
                    let index = cursor as usize & (RING_SIZE - 1);
                    let sequence =
                        AtomicU32::from_ptr(queue.add(8 + index * size_of::<u32>()).cast());
                    while sequence.load(Ordering::Acquire) != cursor {
                        assert!(Instant::now() < deadline, "ring did not free a slot");
                        hint::spin_loop();
                    }
                    write.store(cursor.wrapping_add(1), Ordering::Relaxed);
                    if this_index % 32 == 0 {
                        thread::yield_now();
                    }
                    AtomicU64::from_ptr(queue.add(VALUE_OFFSET + index * size_of::<u64>()).cast())
                        .store(this_index + 1, Ordering::Relaxed);
                    sequence.store(cursor.wrapping_add(1), Ordering::Release);
                }
            }
        });
        assert!(
            consumed
                .iter()
                .all(|this_consumed| this_consumed.load(Ordering::Relaxed) == 1)
        );
        buffer
    }
}
