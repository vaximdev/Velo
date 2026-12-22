//! Small device-local overwrite-before-read buffers placed together in 4 MiB
//! heaps (`VELO_CARD_POOL`, on by default; `0` disables).
//!
//! Every committed resource in device-local memory costs 256 KiB of VRAM on
//! AMD (and a kernel paging call on all GPUs) even for a 256-byte indirect
//! budget or a few-dozen-byte piece-hash buffer. Packing buffers <= 256 KiB
//! that are always written before read into 4 MiB heaps (64 KiB slots) with
//! refcount-gated reclamation avoids both VRAM bloat and kernel alloc churn.
//!
//! Buffers that rely on OS zero-initialization (title buffer copies that may
//! be read unwritten) do NOT use this pool.

use crate::host;
use crate::hostmem;
use crate::hostmem::Place;
use crate::residency;
use crate::residency::Priority;
use std::collections::HashMap;
use std::env;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// Bytes of one heap.
const BLOCK: u64 = 4 << 20;
/// Bytes of one slot: a buffer's placement alignment.
const SLOT: u64 = 64 << 10;
/// Slots in a block: one bit each in [`Block::used`].
const SLOTS: u32 = (BLOCK / SLOT) as u32;
/// Largest buffer placed here (four slots = 256 KiB).
pub(crate) const MOST: u64 = 256 << 10;
/// Free slots are reclaimed at most this often unless room is needed.
const RECLAIM_EVERY: Duration = Duration::from_secs(1);

struct Block {
    heap: ID3D12Heap,
    used: u64,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Block {}

#[derive(Default)]
struct Pool {
    blocks: Vec<Block>,
    /// Each buffer placed (by raw pointer), the pool's own reference to it,
    /// its block, first slot and slot count.
    live: HashMap<usize, (ID3D12Resource, usize, u32, u32)>,
    reclaimed: Option<Instant>,
}
// SAFETY: D3D12 resources and heaps are free-threaded.
unsafe impl Send for Pool {}

static POOL: Mutex<Option<Pool>> = Mutex::new(None);

/// Whether small overwrite-before-read device-local buffers use the pool
/// (`VELO_CARD_POOL=0` disables).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !env::var("VELO_CARD_POOL").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

/// The bits of `n` slots from `first`.
fn mask(first: u32, number: u32) -> u64 {
    (if number >= 64 {
        u64::MAX
    } else {
        (1u64 << number) - 1
    }) << first
}

impl Pool {
    /// Reclaims slots whose buffer only the pool still references.
    fn reclaim(&mut self) {
        self.reclaimed = Some(Instant::now());
        let blocks = &mut self.blocks;
        self.live.retain(|_, (buffer, block, first, n)| {
            if host::references(buffer) <= 1 {
                blocks[*block].used &= !mask(*first, *n);
                false
            } else {
                true
            }
        });
    }

    /// Fullest fitting block so sparse blocks drain and can be freed.
    fn room(&self, number: u32) -> Option<(usize, u32)> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| {
                let first =
                    (0..=SLOTS - number).find(|&first| block.used & mask(first, number) == 0)?;
                Some((block.used.count_ones(), index, first))
            })
            .max_by_key(|&(consumed, _, _)| consumed)
            .map(|(_, b, first)| (b, first))
    }

    /// Drops empty blocks beyond `keep_empty` and remaps `live` block indices.
    fn trim_empty(&mut self, keep_empty: usize) -> Vec<ID3D12Heap> {
        self.reclaim();
        let mut kept_empty = 0usize;
        let mut remap = vec![usize::MAX; self.blocks.len()];
        let mut new_blocks = Vec::with_capacity(self.blocks.len());
        let mut discarded = Vec::new();
        for (old_index, block) in self.blocks.drain(..).enumerate() {
            if block.used == 0 {
                if kept_empty < keep_empty {
                    kept_empty += 1;
                    remap[old_index] = new_blocks.len();
                    new_blocks.push(block);
                } else {
                    discarded.push(block.heap);
                }
            } else {
                remap[old_index] = new_blocks.len();
                new_blocks.push(block);
            }
        }
        self.blocks = new_blocks;
        if !discarded.is_empty() {
            for (_, block_index, _, _) in self.live.values_mut() {
                *block_index = remap[*block_index];
            }
        }
        discarded
    }

    /// Reserves `n` contiguous slots in an existing block, returning the
    /// cloned owning heap and the starting slot index so `CreatePlacedResource`
    /// can run outside `POOL` (#100). Reserved bits keep both concurrent callers
    /// and `trim_empty` away from the block until committed or rolled back.
    fn reserve_existing(&mut self, number: u32) -> Option<(ID3D12Heap, u32)> {
        if self
            .reclaimed
            .is_none_or(|this_reclaimed| this_reclaimed.elapsed() >= RECLAIM_EVERY)
        {
            self.reclaim();
        }
        let location = self.room(number).or_else(|| {
            self.reclaim();
            self.room(number)
        })?;
        let (block, first) = location;
        self.blocks[block].used |= mask(first, number);
        Some((self.blocks[block].heap.clone(), first))
    }

    fn adopt_heap_and_reserve(
        &mut self,
        heap: ID3D12Heap,
        number: u32,
    ) -> ((ID3D12Heap, u32), Option<ID3D12Heap>) {
        if let Some(existing) = self.reserve_existing(number) {
            return (existing, Some(heap));
        }
        hostmem::heap_of_pieces(Place::Card, BLOCK);
        host::name(&heap, || "small device-local buffer pool".into());
        let reserved_heap = heap.clone();
        self.blocks.push(Block {
            heap,
            used: mask(0, number),
        });
        if self.blocks.len() % 16 == 1 {
            let used: u64 = self
                .blocks
                .iter()
                .map(|block| u64::from(block.used.count_ones()) * SLOT)
                .sum();
            tracing::debug!(
                blocks = self.blocks.len(),
                mb = (self.blocks.len() as u64 * BLOCK) >> 20,
                used_mb = used >> 20,
                buffers = self.live.len(),
                "small device-local buffers: added pool heap (VELO_CARD_POOL)"
            );
        }
        ((reserved_heap, 0), None)
    }

    fn find_block_by_raw(&self, heap_raw: usize) -> Option<usize> {
        self.blocks
            .iter()
            .position(|block| block.heap.as_raw() as usize == heap_raw)
    }

    fn commit_reservation(
        &mut self,
        heap_raw: usize,
        first: u32,
        number: u32,
        buffer: ID3D12Resource,
    ) -> ID3D12Resource {
        if let Some(block) = self.find_block_by_raw(heap_raw) {
            self.live.insert(
                buffer.as_raw() as usize,
                (buffer.clone(), block, first, number),
            );
        }
        buffer
    }

    fn release_reservation(&mut self, heap_raw: usize, first: u32, number: u32) {
        if let Some(block) = self.find_block_by_raw(heap_raw) {
            self.blocks[block].used &= !mask(first, number);
        }
    }
}

fn create_pool_heap(device: &ID3D12Device) -> Option<ID3D12Heap> {
    let descriptor = D3D12_HEAP_DESC {
        SizeInBytes: BLOCK,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation of a device-local heap outside `POOL`.
    if let Err(e) = unsafe { device.CreateHeap(&descriptor, &mut heap) } {
        tracing::warn!(error = %e, "card_pool: no heap for small buffers; falling back to committed");
        return None;
    }
    let heap = heap?;
    residency::set_heap(device, &heap, Priority::Elevated);
    Some(heap)
}

/// Reclaims dropped buffers and retires empty 4 MiB heaps beyond `keep_empty`.
pub(crate) fn trim(keep_empty: usize) {
    let (dropped, remaining) = {
        let mut lock_guard = POOL.lock().unwrap_or_else(|error| error.into_inner());
        let Some(pool) = lock_guard.as_mut() else {
            return;
        };
        let discarded = pool.trim_empty(keep_empty);
        (discarded, pool.blocks.len())
    };
    if !dropped.is_empty() {
        let freed_mb = (dropped.len() as u64 * BLOCK) >> 20;
        tracing::debug!(
            freed_blocks = dropped.len(),
            freed_mb,
            remaining_blocks = remaining,
            remaining_mb = (remaining as u64 * BLOCK) >> 20,
            "small device-local buffers: empty heaps returned (VELO_CARD_POOL)"
        );
        for _ in 0..dropped.len() {
            hostmem::heap_of_pieces_gone(Place::Card, BLOCK);
        }
        host::retire_release_many(dropped.into_iter().map(|heap| (BLOCK as usize, heap)));
    }
}

/// A device-local UAV buffer of `size` bytes placed in a shared 4 MiB heap,
/// starting in `D3D12_RESOURCE_STATE_COMMON` (contents undefined/recycled);
/// returns `None` if disabled, > `MOST`, or creation fails.
pub(crate) fn buffer(device: &ID3D12Device, size: u64) -> Option<ID3D12Resource> {
    if !on() || size == 0 || size > MOST {
        return None;
    }
    let n = size.div_ceil(SLOT) as u32;
    let reserved = {
        let mut lock_guard = POOL
            .lock()
            .unwrap_or_else(|this_error| this_error.into_inner());
        lock_guard
            .get_or_insert_with(Pool::default)
            .reserve_existing(n)
    };
    let (heap, first) = match reserved {
        Some(slot) => slot,
        None => {
            // Create the new 4 MiB heap without holding `POOL` (#100).
            let new_heap = create_pool_heap(device)?;
            let (slot, redundant) = {
                let mut lock_guard = POOL
                    .lock()
                    .unwrap_or_else(|this_error| this_error.into_inner());
                lock_guard
                    .get_or_insert_with(Pool::default)
                    .adopt_heap_and_reserve(new_heap, n)
            };
            // Drop any redundant heap outside `POOL`; nothing ever bound it.
            drop(redundant);
            slot
        }
    };
    let heap_raw = heap.as_raw() as usize;
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: a buffer at a 64 KiB multiple of a buffer heap, inside it, over
    // slots exclusively reserved above while `POOL` is not held (#100).
    let created = unsafe {
        device.CreatePlacedResource(
            &heap,
            u64::from(first) * SLOT,
            &descriptor,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buffer,
        )
    };
    let mut lock_guard = POOL
        .lock()
        .unwrap_or_else(|this_error| this_error.into_inner());
    let pool = lock_guard.get_or_insert_with(Pool::default);
    match created.as_ref().ok().and(buffer) {
        Some(buffer) => Some(pool.commit_reservation(heap_raw, first, n, buffer)),
        None => {
            if let Err(e) = created {
                tracing::warn!(error = %e, size, "card_pool: CreatePlacedResource failed; falling back to committed");
            }
            pool.release_reservation(heap_raw, first, n);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_cover_the_slots_asked() {
        assert_eq!(mask(0, 1), 1);
        assert_eq!(mask(3, 2), 0b11000);
        assert_eq!(mask(0, 64), u64::MAX);
        assert_eq!(mask(60, 4), 0xf << 60);
    }

    #[test]
    fn room_finds_runs_of_free_slots() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let mut pool = Pool::default();
        assert_eq!(pool.room(1), None, "no blocks");
        let descriptor = D3D12_HEAP_DESC {
            SizeInBytes: BLOCK,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut heap: Option<ID3D12Heap> = None;
        unsafe { host.device.CreateHeap(&descriptor, &mut heap) }.unwrap();
        pool.blocks.push(Block {
            heap: heap.unwrap(),
            used: 0b1011,
        });
        assert_eq!(pool.room(1), Some((0, 2)));
        assert_eq!(pool.room(2), Some((0, 4)));
        pool.blocks[0].used = u64::MAX >> 1;
        assert_eq!(pool.room(1), Some((0, 63)));
        assert_eq!(pool.room(2), None);
    }

    #[test]
    fn a_slot_is_taken_again_only_when_nothing_holds_its_buffer() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let location = |resource: &ID3D12Resource| unsafe { resource.GetGPUVirtualAddress() };
        let retained = buffer(&host.device, 64 << 10).expect("placed");
        let place = location(&retained);
        let others: Vec<_> = (0..200)
            .map(|_| buffer(&host.device, 256).expect("placed"))
            .collect();
        assert!(others.iter().all(|another| location(another) != place));
        drop(others);
        drop(retained);
        let mut lock_guard = POOL.lock().unwrap();
        lock_guard.as_mut().unwrap().reclaim();
        let used_bytes: u64 = lock_guard
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .map(|block| u64::from(block.used.count_ones()) * SLOT)
            .sum();
        drop(lock_guard);
        assert!(used_bytes < 200 * SLOT);
    }

    #[test]
    fn reserved_slot_survives_trim_empty_and_can_be_rolled_back() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let mut pool = Pool::default();
        let pool_heap = create_pool_heap(&host.device).expect("heap 0");
        let h1 = create_pool_heap(&host.device).expect("heap 1");
        pool.blocks.push(Block {
            heap: pool_heap,
            used: 0,
        });
        let h1_raw = h1.as_raw() as usize;
        pool.blocks.push(Block { heap: h1, used: 0 });
        // Reserve in block 1 while block 0 is empty, then trim block 0.
        pool.blocks[1].used |= mask(4, 2);
        let discarded = pool.trim_empty(0);
        assert_eq!(discarded.len(), 1);
        assert_eq!(pool.blocks.len(), 1);
        assert_eq!(pool.find_block_by_raw(h1_raw), Some(0));
        assert_eq!(pool.blocks[0].used, mask(4, 2));
        // Rollback clears the reserved bits even after block index shifted 1 -> 0.
        pool.release_reservation(h1_raw, 4, 2);
        assert_eq!(pool.blocks[0].used, 0);
    }
}
