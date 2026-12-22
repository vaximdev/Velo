# Local changes to D3D12 Memory Allocator

`D3D12MemAlloc.h` and `D3D12MemAlloc.cpp` are AMD's D3D12 Memory Allocator 3.3.0 as released, with the changes below. Each one is marked `velo:` in the code, except `AllocateDenser` (below), which is found by its name. `shim.cpp` is ours and is not part of the release. To update the allocator, take the new release and apply these changes again.

## TLSF lookup misses start at the end of the lists

`BlockMetadata_TLSF::CreateAllocationRequest` initializes both list indices to `m_ListsCount`. A failed lookup leaves the index untouched. When the larger-bucket lookup misses, only the request's own bucket can fit, and the allocator has already walked it and checked the tail. The fallback walk then ends regardless of `VELO_TEXHEAP_FAST_SEARCH`.

## Empty blocks stay until the layer releases them

Upstream keeps at most one completely empty block per block vector and deletes the others in `BlockVector::Free`. It also deletes a block that empties while the process is over the system's budget, and deletes an empty last block when another block frees a piece.

Here `BlockVector::Free` never deletes a block. The title can read a freed texture seconds after it destroyed it, and when the heap had already been released the device was removed. The layer releases empty blocks itself, once a frame, through the pool functions below (`shim.cpp` `velo_d3d12ma_keep_empty`).

What changed in `BlockVector`:

- `m_HasEmptyBlock` became `m_EmptyBlockCount`, the number of empty blocks now. `CreateBlock` and `Free` raise it, and `CommitAllocationRequest` lowers it when an empty block takes a piece. `GetEmptyBlockCount` reads it without a pass over the blocks.
- `NormalBlock::m_EmptySinceMs` is the `GetTickCount64()` time at which the block last became empty. `CreateBlock` and `Free` set it.
- `FindOldestEmptyBlock` finds the block that has been empty the longest. `GetOldestEmptySince` reads its time under the read lock, and `ReleaseOldestEmptyBlock` deletes it under the write lock (the heap itself is released after the lock), never below the vector's minimum block count.

The same holds in the allocator's default pools, which the layer does not use: an empty block there is never released. Defragmentation is not used by the layer and was not changed.

## Pool functions

`Pool` has three public functions that call the block vector's: `GetEmptyBlockCount`, `GetOldestEmptySince` and `ReleaseOldestEmptyBlock`. They are declared in `D3D12MemAlloc.h` with a `velo:` note.

## Placing a piece in a fuller block

`Pool::AllocateDenser` and `BlockVector::AllocateDenser` place a piece in a block the pool already has, never in a new one. Under the write lock the blocks are sorted by free size and tried fullest first with the minimum-memory strategy, skipping `excludeHeap`, every empty block and every block with fewer than `minTakenBytes` allocated. `shim.cpp` `velo_d3d12ma_relocate` uses it to move a texture out of a sparse heap into a denser one, so a move never lands in the heap it leaves, in a sparser heap or in an empty block the layer keeps. `BlockVector::Free` is unchanged by it: empty blocks still stay until the layer releases them. Both refuse a request before touching a block: `Pool::AllocateDenser` nulls the output and returns `E_INVALIDARG` for a missing argument, a size of 0 or `UINT64_MAX`, or an alignment that is not a power of two, and `BlockVector::AllocateDenser` returns `E_OUTOFMEMORY` when the size or alignment cannot fit one block, without overflowing.
