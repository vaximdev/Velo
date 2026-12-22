// The layer's use of D3D12 Memory Allocator (D3D12MemAlloc.h, D3D12MemAlloc.cpp: AMD's, v3.3.0, as
// released; LICENSE.txt, NOTICES.txt), as C functions for `velo_gpu::texheap`.
//
// A texture is placed in a piece of a heap of one of three pools of the allocator's: by what the heap
// may hold (textures that are targets, and those that are not: as the lowest heap tier wants them),
// and the textures placed on 4 KiB apart from the others (below).
// The pools have a fixed heap size. That is what keeps the allocator's own budget rule out: in its
// default pools, and in a pool that sizes its heaps itself, an allocation made while the process is
// over the system's budget gets a heap of its own before the heaps there are looked at
// (`CalcAllocationParams`, `AllocateMemory`), so their free space is never taken again and every
// texture is a heap. A pool with a fixed heap size has no such path. Whether a pool may make a heap
// is reported against the caller's budget only after existing heaps have been tried.
//
// A small texture is placed on 4 KiB where the host allows it (`on_4k`): at the default alignment
// every texture takes a multiple of 64 KiB, and most streamed textures are smaller than that. The
// allocator asks for it only on its own `CreateResource` path, which would own the texture; here
// the caller's `AllocateMemory` is given the sizes the device answers. These textures have heaps of
// their own: tens of thousands of pieces of a few KiB, taken and given back among pieces of
// megabytes, leave free space in which no large texture fits, and a heap is then made for one with
// hundreds of megabytes free (a drive as a Series S: 12 heaps made so with 600 to 870 MB free).
//
// The piece is the texture's private data, so it goes back to the allocator when the host destroys
// the texture, whoever held it last.
#include "D3D12MemAlloc.h"
#include <algorithm>
#include <atomic>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <new>
#include <unordered_map>
#include <vector>

static const UINT64 LARGE_CARD_VRAM = UINT64(19968) << 20;
static std::atomic<bool> large_card{false};

static D3D12MA::ALLOCATION_FLAGS texheap_fit() {
    static const D3D12MA::ALLOCATION_FLAGS flags = [] {
        const char* v = std::getenv("VELO_TEXHEAP_FIT");
        const bool fit = (v && *v) ? std::strcmp(v, "0") != 0 : !large_card.load();
        return fit ? D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY : D3D12MA::ALLOCATION_FLAG_NONE;
    }();
    return flags;
}

extern "C" BOOL velo_d3d12ma_best_fit() {
    return texheap_fit() == D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY;
}

// {5C2E8E1B-93F4-4B0C-A6D1-3E7F0B2A9C44}
static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };

namespace D3D12MA {
// D3D12MemAlloc.cpp: the TLSF worst-case search narrowed to the lists that can hold the allocation.
extern std::atomic<bool> g_VeloTlsfNarrowSearch;
}

extern "C" void velo_d3d12ma_set_narrow_search(BOOL enabled) {
    D3D12MA::g_VeloTlsfNarrowSearch.store(enabled != 0, std::memory_order_relaxed);
}

static const int KINDS = 4;
static const int TIERS = 4;
static const int FULL = TIERS - 1;

using Credit = void (*)(UINT64 bytes);

struct VeloLedger {
    void* ctx;
    int (*reserve)(void* ctx, UINT64 bytes);
    void (*settle)(void* ctx, UINT64 grown);
};

static const int LEDGER_WITHIN = 1;
static const int LEDGER_PAST = 2;
static const int LEDGER_TRACKED = 4;
static const UINT32 HOW_REFUSED = 32;

struct Heaps {
    D3D12MA::Allocator* allocator;
    // [0] textures that are no targets, [1] targets, [2] textures placed on 4 KiB (no targets).
    D3D12MA::Pool* pools[KINDS][TIERS] = {};
    UINT64 block = 0;
    bool track = false;
    bool ramp = false;
    std::mutex lock;
    std::mutex grow;
    std::atomic<Credit> credit{nullptr};
    struct Held {
        UINT64 taken;
        UINT64 size;
        int pool;
    };
    std::unordered_map<ID3D12Heap*, Held> taken;
};

static UINT64 tier_block(const Heaps* heaps, int tier) { return heaps->block >> (FULL - tier); }

struct Piece final : IUnknown {
    std::atomic<ULONG> refs{1};
    Heaps* heaps;
    D3D12MA::Allocation* allocation;
    ID3D12Heap* heap;
    UINT64 size;
    UINT64 heap_size;
    UINT64 ledgered;
    int pool;
    bool tracked;

    Piece(Heaps* h, D3D12MA::Allocation* a, int p, int tier, UINT64 owed)
        : heaps(h), allocation(a), heap(a->GetHeap()), size(a->GetSize()),
          heap_size(p >= 0 ? tier_block(h, tier) : a->GetSize()), ledgered(owed), pool(p),
          tracked(p >= 0 && h->track) {
        if (tracked) {
            std::lock_guard<std::mutex> g(heaps->lock);
            Heaps::Held& held = heaps->taken[heap];
            held.taken += size;
            held.size = heap_size;
            held.pool = pool;
        }
    }
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** out) override {
        if (IsEqualIID(riid, IID_IUnknown)) {
            *out = static_cast<IUnknown*>(this);
            AddRef();
            return S_OK;
        }
        *out = nullptr;
        return E_NOINTERFACE;
    }
    ULONG STDMETHODCALLTYPE AddRef() override { return ++refs; }
    ULONG STDMETHODCALLTYPE Release() override {
        const ULONG left = --refs;
        if (left == 0) {
            if (tracked) {
                std::lock_guard<std::mutex> g(heaps->lock);
                auto it = heaps->taken.find(heap);
                if (it != heaps->taken.end()) {
                    it->second.taken -= (std::min)(it->second.taken, size);
                    if (it->second.taken == 0) heaps->taken.erase(it);
                }
            }
            allocation->Release();
            const Credit credit = heaps->credit.load();
            if (ledgered && credit) credit(ledgered);
            delete this;
        }
        return left;
    }
};

template <typename F>
static void each_pool(Heaps* heaps, F f) {
    for (int kind = 0; kind < KINDS; ++kind)
        for (int tier = 0; tier < TIERS; ++tier)
            if (heaps->pools[kind][tier]) f(heaps->pools[kind][tier], tier);
}

static UINT64 pool_block_bytes(D3D12MA::Pool* pool) {
    D3D12MA::Statistics s = {};
    pool->GetStatistics(&s);
    return s.BlockBytes;
}

static Piece* piece_of(ID3D12Resource* texture) {
    IUnknown* held = nullptr;
    UINT size = sizeof(held);
    if (FAILED(texture->GetPrivateData(PIECE, &size, &held)) || size != sizeof(held) || !held) return nullptr;
    return static_cast<Piece*>(held);
}

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

// The allocator and its pools of heaps of `block` bytes.
extern "C" HRESULT velo_d3d12ma_create_ramped(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, BOOL track,
                                               BOOL ramp, Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    // A heap is not zeroed at its making: a piece holds what the texture before it held anyway.
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    Heaps* made = nullptr;
    try {
        made = new Heaps();
    } catch (const std::bad_alloc&) {
        return E_OUTOFMEMORY;
    }
    made->block = block;
    made->track = track != FALSE;
    made->ramp = ramp != FALSE && (block >> FULL) >= D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT;
    DXGI_ADAPTER_DESC adapter_desc = {};
    if (adapter && SUCCEEDED(adapter->GetDesc(&adapter_desc)))
        large_card.store(adapter_desc.DedicatedVideoMemory >= LARGE_CARD_VRAM);
    made->allocator = nullptr;
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made->allocator);
    for (int kind = 0; SUCCEEDED(hr) && kind < KINDS; ++kind) {
        for (int tier = made->ramp ? 0 : FULL; SUCCEEDED(hr) && tier < TIERS; ++tier) {
            D3D12MA::POOL_DESC pool = {};
            pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
            pool.HeapFlags = holds(kind == 1) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
            pool.BlockSize = tier_block(made, tier);
            hr = made->allocator->CreatePool(&pool, &made->pools[kind][tier]);
        }
    }
    if (FAILED(hr)) {
        each_pool(made, [](D3D12MA::Pool* pool, int) { pool->Release(); });
        if (made->allocator) made->allocator->Release();
        delete made;
        return hr;
    }
    *heaps = made;
    return S_OK;
}

extern "C" HRESULT velo_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, BOOL track,
                                        Heaps** heaps) {
    return velo_d3d12ma_create_ramped(device, adapter, block, track, FALSE, heaps);
}

extern "C" void velo_d3d12ma_set_credit(Heaps* heaps, Credit credit) { heaps->credit.store(credit); }

// The most a texture takes at the default alignment for the small alignment to be asked for it.
// The host allows 4 KiB for a texture whose most detailed level is 64 KiB at most, and such a
// texture with all its levels takes under 128 KiB; the device says whether one asked is allowed.
static const UINT64 SMALL_MOST = 128 << 10;

// What `desc` takes placed on 4 KiB, where that is allowed and is less than `whole` (what it takes
// at the default alignment): `desc` then names that alignment, as the placed texture's description
// must. Not for a target (the host allows those only the default) nor a texture of several samples.
// A host that cannot place on 4 KiB answers with the default alignment, with a size made larger so
// that it can align the texture itself (vkd3d-proton, where the driver wants more), or with no
// size: each leaves `desc` as it was.
static bool on_4k(ID3D12Device* device, D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* whole) {
    if (whole->SizeInBytes > SMALL_MOST || desc->Alignment != 0 || desc->SampleDesc.Count != 1 ||
        desc->Layout != D3D12_TEXTURE_LAYOUT_UNKNOWN || desc->Dimension == D3D12_RESOURCE_DIMENSION_BUFFER ||
        (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)))
        return false;
    desc->Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    const D3D12_RESOURCE_ALLOCATION_INFO on = device->GetResourceAllocationInfo(0, 1, desc);
    if (on.SizeInBytes != UINT64_MAX && on.Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT &&
        on.SizeInBytes < whole->SizeInBytes) {
        *whole = on;
        return true;
    }
    desc->Alignment = 0;
    return false;
}

// The device's allocation requirements depend on the full description, not
// on a texture's contents or initial state. Cache both alignments together;
// each recording thread has a small, bounded table and takes no shared lock.
struct TextureRequirements {
    const Heaps* owner;
    D3D12_RESOURCE_DESC desc;
    D3D12_RESOURCE_ALLOCATION_INFO whole;
    D3D12_RESOURCE_ALLOCATION_INFO small_info;
    bool has_small;
};

static constexpr UINT32 REQUIREMENT_SLOTS = 512;
static thread_local TextureRequirements requirements[REQUIREMENT_SLOTS] = {};

static bool same_description(const D3D12_RESOURCE_DESC& a, const D3D12_RESOURCE_DESC& b) {
    return a.Dimension == b.Dimension && a.Alignment == b.Alignment && a.Width == b.Width &&
           a.Height == b.Height && a.DepthOrArraySize == b.DepthOrArraySize && a.MipLevels == b.MipLevels &&
           a.Format == b.Format && a.SampleDesc.Count == b.SampleDesc.Count &&
           a.SampleDesc.Quality == b.SampleDesc.Quality && a.Layout == b.Layout && a.Flags == b.Flags;
}

static TextureRequirements texture_requirements(Heaps* heaps, ID3D12Device* device,
                                                const D3D12_RESOURCE_DESC& desc, bool* hit) {
    const UINT64 fields[] = { static_cast<UINT64>(desc.Dimension), desc.Alignment, desc.Width, desc.Height,
        desc.DepthOrArraySize, desc.MipLevels, static_cast<UINT64>(desc.Format), desc.SampleDesc.Count,
        desc.SampleDesc.Quality, static_cast<UINT64>(desc.Layout), static_cast<UINT64>(desc.Flags) };
    UINT64 hash = 14695981039346656037ull;
    for (UINT64 value : fields) hash = (hash ^ value) * 1099511628211ull;
    auto& entry = requirements[(hash ^ (hash >> 32)) & (REQUIREMENT_SLOTS - 1)];
    *hit = entry.owner == heaps && same_description(entry.desc, desc);
    if (*hit) return entry;

    TextureRequirements next = {};
    next.owner = heaps;
    next.desc = desc;
    next.whole = device->GetResourceAllocationInfo(0, 1, &desc);
    if (next.whole.SizeInBytes != UINT64_MAX) {
        auto small_desc = desc;
        next.small_info = next.whole;
        next.has_small = on_4k(device, &small_desc, &next.small_info);
        entry = next;
    }
    return next;
}

// A texture of `desc` in `state`, placed in a piece of `info`'s size and alignment (what the device
// answered for `desc`) of a heap, of the pool of the textures on 4 KiB with `on_small`; `how` as
// `velo_d3d12ma_texture`'s, without the 4.
using PlaceCommon = HRESULT (*)(ID3D12Device* device, ID3D12Heap* heap, UINT64 offset,
                                const D3D12_RESOURCE_DESC* desc, ID3D12Resource** texture);
static std::atomic<PlaceCommon> g_place_common{nullptr};

extern "C" void velo_d3d12ma_set_place_common(PlaceCommon fn) {
    g_place_common.store(fn, std::memory_order_release);
}

static HRESULT made_at(ID3D12Device* device, Piece* piece, const D3D12_RESOURCE_DESC* desc,
                       D3D12_RESOURCE_STATES state, ID3D12Resource** texture) {
    *texture = nullptr;
    HRESULT hr;
    if (state == static_cast<D3D12_RESOURCE_STATES>(-1)) {
        PlaceCommon common = g_place_common.load(std::memory_order_acquire);
        hr = common ? common(device, piece->heap, piece->allocation->GetOffset(), desc, texture) : E_INVALIDARG;
    } else {
        hr = device->CreatePlacedResource(piece->heap, piece->allocation->GetOffset(), desc, state, nullptr,
                                          IID_PPV_ARGS(texture));
    }
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    return hr;
}

static HRESULT made_in(Heaps* heaps, ID3D12Device* device, D3D12MA::Allocation* allocation, int pool, int tier,
                       UINT64 owed, const D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_STATES state,
                       ID3D12Resource** texture) {
    *texture = nullptr;
    Piece* piece = nullptr;
    try {
        piece = new Piece(heaps, allocation, pool, tier, owed);
    } catch (const std::bad_alloc&) {
        allocation->Release();
        const Credit credit = heaps->credit.load();
        if (owed && credit) credit(owed);
        return E_OUTOFMEMORY;
    }
    return made_at(device, piece, desc, state, texture);
}

static int growth_tier(Heaps* heaps, int kind, UINT64 size) {
    if (!heaps->ramp) return FULL;
    UINT64 existing = 0;
    for (int tier = 0; tier < TIERS; ++tier) {
        D3D12MA::Pool* pool = heaps->pools[kind][tier];
        if (!pool) continue;
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        if (s.BlockCount) existing = (std::max)(existing, tier_block(heaps, tier));
    }
    int tier = FULL;
    while (tier > 0) {
        const UINT64 smaller = tier_block(heaps, tier - 1);
        if (smaller <= existing || smaller < size * 2) break;
        --tier;
    }
    return tier;
}

static HRESULT committed(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                         const D3D12_RESOURCE_ALLOCATION_INFO* info, int target, D3D12_RESOURCE_STATES state,
                         const VeloLedger* ledger, ID3D12Resource** texture, UINT32* how) {
    const int granted = ledger->reserve(ledger->ctx, info->SizeInBytes);
    if (!(granted & (LEDGER_WITHIN | LEDGER_PAST))) {
        *how = HOW_REFUSED;
        return E_OUTOFMEMORY;
    }
    D3D12MA::ALLOCATION_DESC own = {};
    own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
    own.ExtraHeapFlags = holds(target);
    own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
    D3D12MA::Allocation* piece = nullptr;
    const HRESULT hr = heaps->allocator->AllocateMemory(&own, info, &piece);
    const UINT64 grown = SUCCEEDED(hr) ? piece->GetSize() : 0;
    ledger->settle(ledger->ctx, grown);
    *how = 2;
    if (FAILED(hr)) return hr;
    const UINT64 owed = (granted & LEDGER_TRACKED) ? grown : 0;
    return made_in(heaps, device, piece, -1, FULL, owed, desc, state, texture);
}

static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, bool stays, D3D12_RESOURCE_STATES state,
                     const VeloLedger* ledger, ID3D12Resource** texture, UINT32* how) {
    *texture = nullptr;
    *how = 0;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    if (info->SizeInBytes > heaps->block) return committed(heaps, device, desc, info, target, state, ledger, texture, how);
    const int pool = target ? 1 : stays ? 3 : on_small ? 2 : 0;
    D3D12MA::Allocation* piece = nullptr;
    D3D12MA::ALLOCATION_DESC in = {};
    in.Flags = texheap_fit() | D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE;
    for (int tier = FULL; tier >= 0; --tier) {
        if (!heaps->pools[pool][tier]) continue;
        in.CustomPool = heaps->pools[pool][tier];
        if (SUCCEEDED(heaps->allocator->AllocateMemory(&in, info, &piece))) {
            *how = 8;
            return made_in(heaps, device, piece, pool, tier, 0, desc, state, texture);
        }
    }
    const int tier = growth_tier(heaps, pool, info->SizeInBytes);
    const int granted = ledger->reserve(ledger->ctx, tier_block(heaps, tier));
    if (!(granted & (LEDGER_WITHIN | LEDGER_PAST))) {
        *how = HOW_REFUSED;
        return E_OUTOFMEMORY;
    }
    in.CustomPool = heaps->pools[pool][tier];
    in.Flags = texheap_fit();
    HRESULT hr;
    UINT64 grown = 0;
    {
        std::lock_guard<std::mutex> g(heaps->grow);
        const UINT64 before = pool_block_bytes(in.CustomPool);
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        const UINT64 after = pool_block_bytes(in.CustomPool);
        grown = after > before ? after - before : 0;
    }
    ledger->settle(ledger->ctx, grown);
    *how = (granted & LEDGER_PAST) ? 1 : 0;
    if (FAILED(hr)) return hr;
    return made_in(heaps, device, piece, pool, tier, 0, desc, state, texture);
}

// A texture of `asked` in `state`, placed in a piece of a heap; `bytes` is the piece's size.
// Existing space is used first (`how` 8), then growth is checked against the current budget
// (`how` 1 if above target). A texture larger than a heap gets a heap of its own (`how` 2).
// `how` has 16 added when allocation requirements were reused, 4 for a texture placed on
// 4 KiB, and `saved` is what that took less than the default alignment would have. A texture the
// device said it places on 4 KiB and then does not is placed at the default alignment.
extern "C" HRESULT velo_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           D3D12_RESOURCE_STATES state, BOOL persistent, const VeloLedger* ledger,
                                           ID3D12Resource** texture, UINT64* bytes, UINT32* how, UINT64* saved) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    D3D12_RESOURCE_DESC desc = *asked;
    bool hit = false;
    const auto info = texture_requirements(heaps, device, desc, &hit);
    const UINT32 cached = hit ? 16 : 0;
    if (info.whole.SizeInBytes == UINT64_MAX) return E_INVALIDARG;
    if (info.has_small) {
        desc.Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
        *bytes = info.small_info.SizeInBytes;
        if (SUCCEEDED(place(heaps, device, &desc, &info.small_info, true, persistent != FALSE, state, ledger, texture, how))) {
            *how |= 4 | cached;
            *saved = info.whole.SizeInBytes - info.small_info.SizeInBytes;
            return S_OK;
        }
        if (*how & HOW_REFUSED) return E_OUTOFMEMORY;
        desc.Alignment = asked->Alignment;
    }
    *bytes = info.whole.SizeInBytes;
    const HRESULT result = place(heaps, device, &desc, &info.whole, false, persistent != FALSE, state, ledger, texture, how);
    *how |= cached;
    return result;
}

// The bytes of the allocator's heaps of the card's own memory, and those of them in pieces taken (the
// allocator's own counts; no pass over its heaps).
extern "C" void velo_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    D3D12MA::Budget own = {};
    heaps->allocator->GetBudget(&own, nullptr);
    *all = own.Stats.BlockBytes;
    *taken = own.Stats.AllocationBytes;
}

extern "C" void velo_d3d12ma_where(Heaps* heaps, ID3D12Resource* texture, UINT64* heap, UINT64* taken, UINT64* size) {
    *heap = 0;
    *taken = 0;
    *size = 0;
    Piece* piece = piece_of(texture);
    if (!piece) return;
    if (piece->tracked) {
        std::lock_guard<std::mutex> g(heaps->lock);
        auto it = heaps->taken.find(piece->heap);
        *heap = reinterpret_cast<UINT64>(piece->heap);
        *taken = it == heaps->taken.end() ? 0 : it->second.taken;
        *size = it == heaps->taken.end() ? piece->heap_size : it->second.size;
    }
    piece->Release();
}

extern "C" void velo_d3d12ma_sparse(Heaps* heaps, UINT64 most, UINT64* sparse, UINT64 cap, UINT64* count, UINT64* free) {
    *count = 0;
    *free = 0;
    struct Candidate {
        UINT64 taken;
        ID3D12Heap* heap;
        int pool;
    };
    std::vector<Candidate> found;
    UINT64 elsewhere[KINDS] = {};
    try {
        std::lock_guard<std::mutex> g(heaps->lock);
        found.reserve(heaps->taken.size());
        for (const auto& [heap, held] : heaps->taken) {
            if (held.pool != 0 && held.pool != 2) continue;
            const UINT64 taken = held.taken;
            if (taken * 1000 <= held.size * most)
                found.push_back(Candidate{taken, heap, held.pool});
            else
                elsewhere[held.pool] += held.size - (std::min)(taken, held.size);
        }
    } catch (const std::bad_alloc&) {
        return;
    }
    std::sort(found.begin(), found.end(), [](const Candidate& a, const Candidate& b) { return a.taken < b.taken; });
    UINT64 usable_free = 0;
    bool pool_counted[KINDS] = {};
    for (const auto& c : found) {
        if (elsewhere[c.pool] == 0) continue;
        if (!pool_counted[c.pool]) {
            pool_counted[c.pool] = true;
            usable_free += elsewhere[c.pool];
        }
        if (*count == cap) break;
        sparse[(*count)++] = reinterpret_cast<UINT64>(c.heap);
    }
    *free = usable_free;
}

extern "C" HRESULT velo_d3d12ma_relocate(Heaps* heaps, ID3D12Device* device, ID3D12Resource* old,
                                         D3D12_RESOURCE_STATES state, ID3D12Resource** texture, UINT64* bytes) {
    *texture = nullptr;
    *bytes = 0;
    Piece* from = piece_of(old);
    if (!from) return E_FAIL;
    struct Held {
        Piece* piece;
        ~Held() { piece->Release(); }
    } held{from};
    const int pool = from->pool;
    ID3D12Heap* const old_heap = from->heap;
    if (pool < 0 || pool == 1 || pool == 3 || !from->tracked) return E_FAIL;
#if defined(_MSC_VER) || !defined(_WIN32)
    const D3D12_RESOURCE_DESC desc = old->GetDesc();
#else
    D3D12_RESOURCE_DESC desc;
    old->GetDesc(&desc);
#endif
    bool hit = false;
    const D3D12_RESOURCE_ALLOCATION_INFO info = texture_requirements(heaps, device, desc, &hit).whole;
    if (info.SizeInBytes == UINT64_MAX || info.SizeInBytes == 0) return E_FAIL;
    UINT64 here = 0;
    {
        std::lock_guard<std::mutex> g(heaps->lock);
        auto was = heaps->taken.find(old_heap);
        here = was == heaps->taken.end() ? 0 : was->second.taken;
    }
    D3D12MA::ALLOCATION_DESC in = {};
    in.Flags = D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE | D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY;
    HRESULT hr = E_OUTOFMEMORY;
    for (int tier = FULL; tier >= 0; --tier) {
        D3D12MA::Pool* const into = heaps->pools[pool][tier];
        if (!into) continue;
        in.CustomPool = into;
        D3D12MA::Allocation* allocation = nullptr;
        hr = into->AllocateDenser(&in, &info, old_heap, here, &allocation);
        if (FAILED(hr)) continue;
        *bytes = allocation->GetSize();
        return made_in(heaps, device, allocation, pool, tier, 0, &desc, state, texture);
    }
    return hr;
}

// The pools' heaps: their count and bytes (a pass over them, for a line said now and then), and how
// many of them are empty and kept. What `velo_d3d12ma_bytes` counts beyond these bytes is in heaps
// of one texture.
extern "C" void velo_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes, UINT64* spare) {
    *count = 0;
    *bytes = 0;
    *spare = 0;
    each_pool(heaps, [&](D3D12MA::Pool* pool, int) {
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
        *spare += pool->GetEmptyBlockCount();
    });
}

// The bytes of the pools' empty heaps together: how many there are, which the pools keep as heaps
// empty and fill (no pass over the heaps), by the heaps' one size.
extern "C" UINT64 velo_d3d12ma_empty_bytes(Heaps* heaps) {
    UINT64 empty = 0;
    each_pool(heaps, [&](D3D12MA::Pool* pool, int tier) { empty += pool->GetEmptyBlockCount() * tier_block(heaps, tier); });
    return empty;
}

// The pool holding the heap that has been empty the longest, and when it emptied (`GetTickCount64`,
// ms); null with no empty heap. A pass over the heaps.
static D3D12MA::Pool* oldest_empty(Heaps* heaps, UINT64* since, int* tier_of = nullptr) {
    D3D12MA::Pool* oldest = nullptr;
    *since = UINT64_MAX;
    each_pool(heaps, [&](D3D12MA::Pool* pool, int tier) {
        UINT64 at = 0;
        if (pool->GetOldestEmptySince(&at) && at < *since) {
            oldest = pool;
            *since = at;
            if (tier_of) *tier_of = tier;
        }
    });
    return oldest;
}

// How long, in ms, the heap that has been empty the longest has been empty, whichever pool holds
// it; 0 with none. A pass over the heaps: for a line, not a frame.
extern "C" UINT64 velo_d3d12ma_oldest_empty_ms(Heaps* heaps) {
    UINT64 since = 0;
    return oldest_empty(heaps, &since) ? GetTickCount64() - since : 0;
}

// Gives empty heaps back to the driver until the pools together hold `max_bytes` of them or fewer,
// the heap that has been empty the longest first, whichever pool holds it (the ceiling is
// `crate::cardmem`'s word, by the card's room). A pool gives no heap back when it empties: a heap
// given back the moment it emptied had a late read of the title's land in its range, so the heaps
// emptied last are the ones kept. Cheap while the pools hold no more than `max_bytes`.
extern "C" UINT64 velo_d3d12ma_keep_empty(Heaps* heaps, UINT64 max_bytes, UINT64 idle_ms) {
    std::lock_guard<std::mutex> g(heaps->grow);
    UINT64 empty = velo_d3d12ma_empty_bytes(heaps);
    UINT64 released = 0;
    for (;;) {
        UINT64 since = 0;
        int tier = FULL;
        D3D12MA::Pool* oldest = oldest_empty(heaps, &since, &tier);
        if (oldest == nullptr) break;
        const bool idle = idle_ms != UINT64_MAX && GetTickCount64() - since >= idle_ms;
        if (empty <= max_bytes && !idle) break;
        if (!oldest->ReleaseOldestEmptyBlock()) break;
        const UINT64 bytes = tier_block(heaps, tier);
        empty -= (std::min)(empty, bytes);
        released += bytes;
    }
    return released;
}
