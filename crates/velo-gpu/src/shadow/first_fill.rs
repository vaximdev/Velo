use crate::copyback::readbacks;
use crate::directslab::FirstFill;
use crate::gut_uma;
use crate::pieces;
use crate::regions;
use std::sync::MutexGuard;
use std::sync::atomic::Ordering;

use super::{
    BufferTable, OWNED_EPOCH, OWNED_IN_FLIGHT, OWNED_WAIT_CV, OWNED_WAIT_MTX, OWNED_WAITERS,
    OWNED_WAITING, Plan, Sends, Shadow,
};

impl Shadow {
    pub(super) fn rebar(&self) -> bool {
        self.direct_slab
            .as_ref()
            .is_some_and(|(_, lease)| lease.rebar)
    }
}

pub(super) struct Producer(usize);

impl Producer {
    pub(super) fn begin(_sends: &MutexGuard<'_, Sends>) -> Self {
        let epoch = OWNED_EPOCH.load(Ordering::Relaxed);
        OWNED_IN_FLIGHT[epoch].fetch_add(1, Ordering::AcqRel);
        OWNED_WAITING.store(true, Ordering::Release);
        Self(epoch)
    }
}

impl Drop for Producer {
    fn drop(&mut self) {
        let previous = OWNED_IN_FLIGHT[self.0].fetch_sub(1, Ordering::SeqCst);
        if previous == 1 && OWNED_WAITERS.load(Ordering::SeqCst) > 0 {
            let _guard = OWNED_WAIT_MTX
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            OWNED_WAIT_CV.notify_all();
        }
    }
}

pub(super) fn planned(table: &BufferTable, key: (u64, usize), end: u64, plan: &Plan) -> bool {
    matches!(plan, Plan::Uploaded(object) if crate::directslab::first_fill_on() && exclusive_srv(table, key, end, object))
}

pub(super) fn still_exclusive(
    table: &BufferTable,
    lookup_key: (u64, usize),
    finish: u64,
    duplicate: &Shadow,
) -> bool {
    duplicate
        .uploaded
        .as_ref()
        .is_some_and(|object| exclusive_srv(table, lookup_key, finish, object))
}

fn exclusive_srv(
    table: &BufferTable,
    lookup_key: (u64, usize),
    finish: u64,
    object: &crate::bufobj::Object,
) -> bool {
    let (begin, length) = (object.start, object.len);
    object.rebar_candidate()
        && lookup_key.0 == begin as u64
        && finish == lookup_key.0 + length as u64
        && !regions::touches_owned(begin, length)
        && !pieces::holds(lookup_key.0, length as u64)
        && !pieces::holds(finish - 1, 1)
        && !readbacks::overlaps(begin, length)
        && !gut_uma::overlaps_range(lookup_key.0, finish)
        && !table
            .map()
            .range((lookup_key.0.saturating_sub(table.max_registered_len), 0)..(finish, 0))
            .rev()
            .any(|(k, e)| *k != lookup_key && e.end > lookup_key.0)
}

pub(super) fn direct_first(duplicate: &Shadow, fill: FirstFill, _ticket: Producer) {
    let source = duplicate.start as *const u8;
    #[cfg(feature = "diagnostics")]
    {
        let object = duplicate
            .uploaded
            .as_ref()
            .expect("direct first fill of a buffer object's copy");
        let mut beside = vec![0; duplicate.len as usize];
        let title = crate::host::read_title(source, &mut beside);
        if !title {
            beside.fill(0);
        }
        fill.write(|target| {
            target.copy_from_slice(&beside);
            title
        });
        crate::bufobj::sent(object, crate::bufobj::Sent::First, &beside);
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        fill.write(|target| crate::host::read_title(source, target));
        crate::bufobj::count_sent(crate::bufobj::Sent::First, duplicate.len);
    }
}

#[cfg(test)]
mod tests {
    use crate::directslab;
    use crate::host::Host;
    use crate::hostmem::Pool;
    use std::ptr;
    use std::slice;
    use std::sync::Arc;

    use super::super::{
        OWNED_SENDS, OwnedSend, Registered, buffers, buffers_mut, find, insert, lost,
        object_written, owned_sends, owned_sends_waiting, register_object, unregister,
    };
    use super::*;
    use crate::bufobj::{Closed, Heap, Object};
    use crate::directslab::{FirstFillStats, first_fill_stats};

    const NATIVE: &[(&str, Option<&str>)] = &[
        ("VELO_REBAR_UPLOADED", Some("1")),
        ("VELO_FED_DIRECT", Some("0")),
        ("VELO_BUFOBJ_DIRTY_UPLOAD", Some("0")),
    ];
    const KILLED: &[(&str, Option<&str>)] = &[
        ("VELO_REBAR_UPLOADED", Some("0")),
        ("VELO_FED_DIRECT", Some("0")),
        ("VELO_BUFOBJ_DIRTY_UPLOAD", Some("0")),
    ];
    const NO_GPU_UPLOAD_HEAP: &[(&str, Option<&str>)] = &[
        ("VELO_REBAR_UPLOADED", Some("1")),
        ("VELO_FED_DIRECT", Some("0")),
        ("VELO_BUFOBJ_DIRTY_UPLOAD", Some("0")),
        ("VKD3D_CONFIG", Some("no_gpu_upload_heap")),
    ];

    fn payload() -> Vec<u8> {
        (0..2049).map(|index| (index % 251) as u8).collect()
    }

    fn small_srv(begin: usize, length: usize) -> Arc<Object> {
        Object::new(
            begin,
            length,
            8,
            1,
            Heap::WcHeap,
            false,
            false,
            false,
            false,
        )
    }

    fn card_bytes(host: &Host, duplicate: &Shadow) -> Vec<u8> {
        let length = duplicate.copy_capacity();
        let back_buffer = host
            .read_back_buffer(Pool::ReadBack, length)
            .expect("readback buffer");
        let list = host.new_list().expect("copy list");
        list.mark_work();
        unsafe {
            list.list.CopyBufferRegion(
                &back_buffer,
                0,
                &duplicate.buffer,
                duplicate.buffer_offset(duplicate.start),
                length,
            )
        };
        list.close();
        host.execute(&[&list]);
        let mut mapped = ptr::null_mut();
        unsafe {
            back_buffer
                .Map(0, None, Some(&mut mapped))
                .expect("map readback");
            let raw_bytes = slice::from_raw_parts(mapped.cast::<u8>(), length as usize).to_vec();
            back_buffer.Unmap(0, None);
            raw_bytes
        }
    }

    fn finish_submission(host: &Host) {
        let list = host.new_list().expect("advance retirement fence");
        list.close();
        host.execute(&[&list]);
    }

    fn staged_bytes(send: &OwnedSend) -> Vec<u8> {
        let mut mapped = ptr::null_mut();
        unsafe {
            send.upload
                .Map(0, None, Some(&mut mapped))
                .expect("map upload memory");
            let raw_bytes = slice::from_raw_parts(
                mapped.cast::<u8>().add(send.offset as usize),
                send.len as usize,
            )
            .to_vec();
            send.upload.Unmap(0, None);
            raw_bytes
        }
    }

    fn first_use_stages_the_whole_object(raw_bytes: &[u8]) {
        let location = raw_bytes.as_ptr() as u64;
        let object = small_srv(location as usize, raw_bytes.len());
        register_object(object.clone());
        let duplicate = find(location, raw_bytes.len() as u64).expect("copy made at first use");
        assert!(!duplicate.rebar());
        assert!(duplicate.direct_slab.is_none());
        let staged = owned_sends(1);
        assert_eq!(staged.len(), 1);
        assert!(Arc::ptr_eq(&staged[0].copy, &duplicate));
        assert_eq!(staged[0].dst_at, duplicate.buffer_offset(location));
        assert_eq!(staged_bytes(&staged[0]), raw_bytes);
        assert_eq!(first_fill_stats(), FirstFillStats::default());
        assert_eq!(directslab::stats(), [0; 4]);
        unregister(0, location);
    }

    #[test]
    fn small_srv_candidates_require_read_only_wc_provenance() {
        let object = Object::new(0x10000, 4096, 8, 1, Heap::WcHeap, true, false, false, false);
        assert!(object.rebar_candidate());
        let created = |length, bind, flag_bits, heap, borrowed, ring| {
            Object::new(
                0x10000, length, bind, flag_bits, heap, false, borrowed, ring, false,
            )
        };
        assert!(created(48 << 10, 8, 1, Heap::WcHeap, false, false).rebar_candidate());
        assert!(created(1, 9, 1, Heap::WcHeap, false, false).rebar_candidate());
        for length in [0, (48 << 10) + 1] {
            assert!(
                !created(length, 8, 1, Heap::WcHeap, false, false).rebar_candidate(),
                "len {length}"
            );
        }
        for bind in [1, 2, 4, 0xa, 0x80, 0x88, 0x104, 0x108, 0x109] {
            assert!(
                !created(1, bind, 1, Heap::WcHeap, false, false).rebar_candidate(),
                "bind {bind:#x}"
            );
        }
        for flag_bits in [0, 2, 3, 0x11, (19 << 7) | 1, (44 << 7) | 1] {
            assert!(
                !created(1, 8, flag_bits, Heap::WcHeap, false, false).rebar_candidate(),
                "flags {flag_bits:#x}"
            );
        }
        for (heap, borrowed, ring) in [
            (Heap::Coherent, false, false),
            (Heap::WcHeap, true, false),
            (Heap::WcHeap, false, true),
        ] {
            assert!(!created(4096, 8, 1, heap, borrowed, ring).rebar_candidate());
        }
        crate::bufobj::lock_opened(&object);
        assert!(!object.rebar_candidate());
        crate::bufobj::lock_closing(&object);
        assert!(object.rebar_candidate());
        object.leave(crate::bufobj::Leave::CopyDest);
        assert!(!object.rebar_candidate());
    }

    #[test]
    fn initialized_kind_zero_keeps_all_uploaded_srv_exclusions() {
        let created = |length, bind, flag_bits, heap, borrowed, ring, initial_data| {
            Object::new(
                0x10000,
                length,
                bind,
                flag_bits,
                heap,
                false,
                borrowed,
                ring,
                initial_data,
            )
        };
        let wcheap = Heap::WcHeap;
        for flag_bits in [0, 0x500, 0x1480, 0x1680] {
            for bind in [8, 9] {
                for length in [1, 48 << 10] {
                    assert!(
                        created(length, bind, flag_bits, wcheap, false, false, true)
                            .rebar_candidate()
                    );
                    assert!(
                        !created(length, bind, flag_bits, wcheap, false, false, false)
                            .rebar_candidate()
                    );
                    assert!(
                        created(length, bind, flag_bits | 1, wcheap, false, false, false)
                            .rebar_candidate()
                    );
                }
            }
        }
        for flag_bits in [2, 3, 0x10, 19 << 7, 44 << 7] {
            assert!(
                !created(1, 8, flag_bits, wcheap, false, false, true).rebar_candidate(),
                "flags {flag_bits:#x}"
            );
        }
        for bind in [1, 2, 4, 0xa, 0x80, 0x88, 0x104, 0x108, 0x109] {
            assert!(
                !created(1, bind, 0, wcheap, false, false, true).rebar_candidate(),
                "bind {bind:#x}"
            );
        }
        for length in [0, (48 << 10) + 1] {
            assert!(
                !created(length, 8, 0, wcheap, false, false, true).rebar_candidate(),
                "len {length}"
            );
        }
        for (heap, borrowed, ring) in [
            (Heap::Coherent, false, false),
            (wcheap, true, false),
            (wcheap, false, true),
        ] {
            assert!(!created(1, 8, 0, heap, borrowed, ring, true).rebar_candidate());
        }
        let object = created(4096, 8, 0x1680, wcheap, false, false, true);
        crate::bufobj::lock_opened(&object);
        assert!(!object.rebar_candidate());
        crate::bufobj::lock_closing(&object);
        assert!(object.rebar_candidate());
        object.leave(crate::bufobj::Leave::ReadLock);
        assert!(!object.rebar_candidate());
    }

    #[test]
    fn empty_drain_waits_for_the_direct_writer_and_preserves_the_next_epoch() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::empty_drain_waits_for_the_direct_writer_and_preserves_the_next_epoch"
            ),
            None,
            || {
                let first = Producer::begin(&OWNED_SENDS.lock().unwrap());
                assert!(owned_sends_waiting());
                let drain = std::thread::spawn(|| owned_sends(1).len());
                let start = std::time::Instant::now();
                while OWNED_WAITERS.load(Ordering::SeqCst) == 0 {
                    assert!(start.elapsed().as_secs() < 3);
                    std::thread::yield_now();
                }
                assert!(!drain.is_finished());
                let close = Producer::begin(&OWNED_SENDS.lock().unwrap());
                assert_ne!(first.0, close.0);
                drop(first);
                assert_eq!(drain.join().unwrap(), 0);
                assert!(owned_sends_waiting());
                drop(close);
                assert!(owned_sends(2).is_empty());
                assert!(!owned_sends_waiting());
            },
        );
    }

    #[test]
    fn exclusive_srv_finds_long_overlaps_beyond_nearer_disjoint_entries() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::exclusive_srv_finds_long_overlaps_beyond_nearer_disjoint_entries"
            ),
            None,
            || {
                let location = 0x10_0000u64;
                let long = 128 << 10;
                let object = Object::new(
                    location as usize,
                    4096,
                    8,
                    1,
                    Heap::WcHeap,
                    true,
                    false,
                    false,
                    false,
                );
                insert(1, location, 4096, Registered::Uploaded(object.clone()));
                let succeeded =
                    || exclusive_srv(&buffers(), (location, 1), location + 4096, &object);
                insert(2, location - 2 * long, 32, Registered::Mirrored);
                insert(3, location - long, long, Registered::Mirrored);
                insert(4, location - 128, 64, Registered::Mirrored);
                assert!(succeeded(), "touching the left edge is disjoint");
                insert(3, location - long, long + 1, Registered::Mirrored);
                assert_eq!(buffers().max_registered_len, long + 1);
                assert!(
                    !succeeded(),
                    "replacement reaches one byte past the left edge"
                );
                unregister(4, location - 128);
                assert!(!succeeded());
                unregister(3, location - long);
                assert!(succeeded());
            },
        );
    }

    #[test]
    fn exclusive_srv_rejects_partial_readback_owned_and_registered_overlaps() {
        crate::cardmem::isolated_gpu_test(
            concat!(
                module_path!(),
                "::exclusive_srv_rejects_partial_readback_owned_and_registered_overlaps"
            ),
            None,
            || {
                let raw_bytes = vec![0u8; 4096];
                let begin = raw_bytes.as_ptr() as usize;
                let location = begin as u64;
                let object = Object::new(
                    begin,
                    4096,
                    8,
                    0x1680,
                    Heap::WcHeap,
                    true,
                    false,
                    false,
                    true,
                );
                let succeeded =
                    || exclusive_srv(&buffers(), (location, 1), location + 4096, &object);
                insert(1, location, 4096, Registered::Uploaded(object.clone()));
                assert!(succeeded());
                crate::copyback::readbacks::created(begin + 2048, 128, false);
                assert!(!succeeded());
                crate::copyback::readbacks::released(begin + 2048);
                assert!(crate::regions::take(begin + 64, 4));
                assert!(!succeeded());
                crate::regions::untake(begin + 64);
                assert!(succeeded());
                insert(2, location + 4095, 32, Registered::Mirrored);
                assert!(!succeeded());
                unregister(2, location + 4095);
                assert!(succeeded());
                unregister(1, location);
            },
        );
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn lookup_fills_a_small_srv_directly_with_the_switch_on_and_stages_its_later_close() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::lookup_fills_a_small_srv_directly_with_the_switch_on_and_stages_its_later_close"
            ),
            Some("32768"),
            NATIVE,
            || {
                let host = crate::host::host().expect("D3D12 host");
                assert!(host.native_gpu_upload());
                let data = payload();
                let location = data.as_ptr() as u64;
                let object = small_srv(location as usize, data.len());
                register_object(object.clone());
                let duplicate = find(location, data.len() as u64).expect("copy made at first use");
                assert!(duplicate.rebar());
                assert!(owned_sends_waiting());
                assert!(owned_sends(1).is_empty());
                let slice = duplicate.copy_capacity();
                assert_eq!(
                    first_fill_stats(),
                    FirstFillStats {
                        live_slices: 1,
                        live_slice_bytes: slice,
                        fills: 1,
                        fill_bytes: data.len() as u64,
                        ..FirstFillStats::default()
                    }
                );
                let on_card = card_bytes(host, &duplicate);
                assert_eq!(&on_card[..data.len()], &data);
                assert!(on_card[data.len()..].iter().all(|&item| item == 0));
                assert!(Arc::ptr_eq(
                    &find(location, data.len() as u64).unwrap(),
                    &duplicate
                ));
                assert_eq!(first_fill_stats().fills, 1);

                assert!(matches!(object_written(&object), Closed::Sent));
                let staged = owned_sends(2);
                assert_eq!(staged.len(), 1);
                assert!(Arc::ptr_eq(&staged[0].copy, &duplicate));
                assert_eq!(staged[0].dst_at, duplicate.buffer_offset(location));
                assert_eq!(staged_bytes(&staged[0]), data);
                drop(staged);

                unregister(0, location);
                drop(duplicate);
                let released = std::time::Instant::now();
                while directslab::stats() != [0; 4] {
                    assert!(
                        released.elapsed().as_secs() < 10,
                        "the released slice keeps its slab"
                    );
                    finish_submission(host);
                    directslab::reclaim();
                }
                assert_eq!(
                    first_fill_stats(),
                    FirstFillStats {
                        fills: 1,
                        fill_bytes: data.len() as u64,
                        ..FirstFillStats::default()
                    }
                );
            },
        );
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn lookup_fills_an_initialized_kind_zero_srv_directly_and_stages_an_uninitialized_one() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::lookup_fills_an_initialized_kind_zero_srv_directly_and_stages_an_uninitialized_one"
            ),
            Some("32768"),
            NATIVE,
            || {
                let host = crate::host::host().expect("D3D12 host");
                let kind_zero = |raw_bytes: &[u8], initial_data| {
                    let begin = raw_bytes.as_ptr() as usize;
                    Object::new(
                        begin,
                        raw_bytes.len(),
                        8,
                        0x1680,
                        Heap::WcHeap,
                        false,
                        false,
                        false,
                        initial_data,
                    )
                };
                let plain = payload();
                let location = plain.as_ptr() as u64;
                register_object(kind_zero(&plain, false));
                let staged = find(location, plain.len() as u64).expect("copy made at first use");
                assert!(!staged.rebar());
                assert_eq!(owned_sends(1).len(), 1);
                assert_eq!(first_fill_stats(), FirstFillStats::default());
                unregister(0, location);

                let data = payload();
                let location = data.as_ptr() as u64;
                register_object(kind_zero(&data, true));
                let duplicate = find(location, data.len() as u64).expect("copy made at first use");
                assert!(duplicate.rebar());
                assert!(owned_sends(2).is_empty());
                assert_eq!(first_fill_stats().fills, 1);
                assert_eq!(&card_bytes(host, &duplicate)[..data.len()], &data);
                unregister(0, location);
            },
        );
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn kill_switch_keeps_the_staged_first_upload_on_a_gpu_upload_adapter() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::kill_switch_keeps_the_staged_first_upload_on_a_gpu_upload_adapter"
            ),
            Some("32768"),
            KILLED,
            || {
                assert!(crate::host::host().expect("D3D12 host").native_gpu_upload());
                assert!(!crate::perf_flags::rebar_uploaded());
                first_use_stages_the_whole_object(&payload());
            },
        );
    }

    #[test]
    #[ignore = "requires vkd3d-proton, whose VKD3D_CONFIG hides the GPU_UPLOAD heap"]
    fn adapter_without_gpu_upload_heap_keeps_the_staged_first_upload() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::adapter_without_gpu_upload_heap_keeps_the_staged_first_upload"
            ),
            Some("32768"),
            NO_GPU_UPLOAD_HEAP,
            || {
                assert!(!crate::host::host().expect("D3D12 host").native_gpu_upload());
                assert!(crate::perf_flags::rebar_uploaded());
                first_use_stages_the_whole_object(&payload());
            },
        );
    }

    #[test]
    #[ignore = "requires a D3D12 adapter with GPU_UPLOAD support"]
    fn first_close_drain_and_unregister_keep_the_winning_slice_alive() {
        crate::cardmem::isolated_gpu_test_env(
            concat!(
                module_path!(),
                "::first_close_drain_and_unregister_keep_the_winning_slice_alive"
            ),
            Some("32768"),
            NATIVE,
            || {
                let host = crate::host::host().expect("D3D12 host");
                let data = payload();
                let location = data.as_ptr() as u64;
                let object = small_srv(location as usize, data.len());
                register_object(object.clone());
                let (loser, unused) = Shadow::uploaded_copy(object.clone(), true).unwrap();
                let (winner, first) = Shadow::uploaded_copy(object.clone(), true).unwrap();
                let duplicate = Arc::new(winner);
                let displacement = duplicate.buffer_offset(location);
                assert_ne!(displacement, 0);
                drop(unused);
                lost(Arc::new(loser));
                assert!(!owned_sends_waiting());

                let mut table = buffers_mut();
                let order = duplicate.bufobj_upload_lock.lock().unwrap();
                let ticket = Producer::begin(&OWNED_SENDS.lock().unwrap());
                table.set_shadow((location, 0), duplicate.clone());
                drop(table);
                let refs = Arc::strong_count(&duplicate);
                let close = std::thread::spawn(move || object_written(&object));
                let drain = std::thread::spawn(|| owned_sends(1).len());
                let start = std::time::Instant::now();
                while Arc::strong_count(&duplicate) == refs
                    || OWNED_WAITERS.load(Ordering::SeqCst) == 0
                {
                    assert!(start.elapsed().as_secs() < 3);
                    std::thread::yield_now();
                }
                unregister(0, location);
                assert!(!close.is_finished() && !drain.is_finished());
                direct_first(&duplicate, first.unwrap(), ticket);
                drop(order);
                assert_eq!(drain.join().unwrap(), 0);
                assert!(matches!(close.join().unwrap(), Closed::Sent));
                let staged = owned_sends(2);
                assert_eq!(staged.len(), 1);
                assert_eq!(staged[0].dst_at, displacement);

                let on_card = card_bytes(host, &duplicate);
                assert_eq!(&on_card[..data.len()], &data);
                assert!(on_card[data.len()..].iter().all(|&item| item == 0));
            },
        );
    }
}
