//! The hooks we place in the title's own code, by build: where each
//! function is, what its first instructions are (the signature a detour
//! checks before it writes, and what it moves), and what the function
//! means to us. Offsets are for one exact executable.

/// A title function to detour.
#[derive(Debug, Clone, Copy)]
pub struct Function {
    /// Its offset in the image.
    pub rva: usize,
    /// Its first whole instructions, five bytes or more: what the detour's
    /// jump displaces. None is a relative branch or a branch's target.
    pub entry: &'static [u8],
    /// Offsets in `entry` of the 32-bit displacements of RIP-relative
    /// operands.
    pub rip_relative: &'static [usize],
}

/// Streamed buffers on the card as pieces of the layer's buffers
/// (`velo_gpu` `pieces`, `apps/velo` `pieces.rs`): the title functions
/// that give a buffer object its GPU address or read one, replaced whole
/// (each with its first instructions, compared before the replacement's
/// jump is written over them), the loads of +0x18 as a GPU address
/// rewritten to read +0x38, and the title functions, globals and offsets the
/// replacements use.
#[derive(Debug, Clone, Copy)]
pub struct Pieces {
    /// `gbuf_create_resource(buf, init) -> byte`: the buffer's memory (its
    /// own allocation when `init` is null or its +0x10 is 0, with `init`'s
    /// +0 source of +8 bytes copied in), a resource object at its GPU
    /// address for a buffer that wants one, +0x18 the memory, +0x38 the GPU
    /// address or, for bind & 4, a constant-view record made from it.
    pub create: Function,
    /// `tex_lock(lock) -> byte`: points the lock at a texture's or a
    /// buffer's memory (`title_tex_lock`: +0 the pointer, +8 and +0xC the
    /// pitches, +0x10 the resource to unmap, +0x18 the size, +0x30 the
    /// resource, +0x38 the subresource).
    pub lock: Function,
    /// `gctx_set_root_srv(context, address, size) -> size` and
    /// `cctx_set_root_srv`: store a root shader resource view's address and
    /// size in the recording context.
    pub graphics_root_view: Function,
    pub compute_root_view: Function,
    /// `xmem_bvh_title_geometry_from_drawable_q(out, geometry, opaque,
    /// own_format)`: a 48-byte ray-tracing geometry from a drawable's.
    pub bvh_geometry: Function,
    /// `gbuf_uav_alias_slot_create_q(slot, key, source) -> byte`: an
    /// unordered-access buffer over the compute graph's constants.
    pub uav_alias: Function,
    /// The thirteen `mov rdx, [reg+18h]` that load a buffer's memory as the
    /// address given to a root view setter.
    pub loads: &'static [Load],
    pub calls: PiecesCalls,
    pub globals: PiecesGlobals,
    /// In the graphics context: the root view's address and size, the
    /// dirty byte (bit 0x10), the transient page whose reference the setter
    /// lets go. In the compute context: the address, the size, the dirty
    /// byte.
    pub graphics_address_at: usize,
    pub graphics_size_at: usize,
    pub graphics_dirty_at: usize,
    pub graphics_page_at: usize,
    pub compute_address_at: usize,
    pub compute_size_at: usize,
    pub compute_dirty_at: usize,
}

/// A load in title code rewritten in place: its bytes and what they become
/// (the same length).
#[derive(Debug, Clone, Copy)]
pub struct Load {
    pub rva: usize,
    pub old: &'static [u8],
    pub new: &'static [u8],
}

/// Title functions the pieces' replacements call, by offset in the image.
#[derive(Debug, Clone, Copy)]
pub struct PiecesCalls {
    /// `xmem_alloc_gpu_memory(gpu_kind, cpu_kind, size, align) -> memory`.
    pub alloc_gpu_memory: usize,
    /// `xmem_free_gpu_memory(cpu_kind, memory)`.
    pub free_gpu_memory: usize,
    /// `gbuf_wants_d3d_resource(buf) -> byte`.
    pub wants_d3d_resource: usize,
    /// `rdev_check_hresult_fatal_q(hr)`.
    pub check_hresult: usize,
    /// `desc_view_pool_alloc_thunk(out)`: a slot of the view pool, its
    /// record's address at `out+0` (56 bytes of room).
    pub view_pool_alloc: usize,
    /// `gctx_transient_page_release_ref(context, page) -> byte`.
    pub transient_page_release: usize,
    /// `tex_get_plane_layout_cached(out, desc, bind, swizzle, plane)`: a
    /// plane's layout (0x6C8 bytes): +0x10 an array slice's bytes; per mip
    /// from +0x38, 0x70 apart: +0 the size, +8 the offset, +0x10 the dword
    /// the lock takes at +0xC, +0x1C the one it takes at +8 (the pitches).
    pub plane_layout: usize,
    /// `d3dx_format_bits_per_element_q(format) -> bits`.
    pub bits_per_element: usize,
    /// `gbuf_new_rw(count, stride, cpu_kind, init, bind, gpu_kind, format,
    /// format2, owner) -> buffer`.
    pub new_rw: usize,
    /// `gbuf_uav_alias_slot_make_views_q(views, buffer)`; the views' release
    /// `sub_141190230(views)`; `gbuf_release_q(buffer)`.
    pub alias_make_views: usize,
    pub alias_views_release: usize,
    pub buffer_release: usize,
}

/// Title globals the pieces' replacements read, by offset in the image.
#[derive(Debug, Clone, Copy)]
pub struct PiecesGlobals {
    /// `g_rdev_device` (its method +0x428 makes a resource at an address)
    /// and `g_rdev_device_main` (byte +0x18: its method +0x88 writes a
    /// constant-view record; else the record is written inline).
    pub device: usize,
    pub device_main: usize,
    /// The resource interface's identifier the creation passes, and the
    /// qword of the buffer description's format, sample count, quality and
    /// layout (`qword_14615C080`).
    pub resource_iid: usize,
    pub buffer_desc: usize,
    /// The pager's windows: A's base, their size, B's base.
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    /// The vtables a buffer object has at its creation when placed in a
    /// streamed resource (`gbuf_place_from_resource`) and when a vertex
    /// buffer (`gbuf_vertex_buffer_create`, a vertex copy's in the arena).
    pub placed_vtable: usize,
    pub vertex_vtable: usize,
}

/// The streaming pager's statements about its physical chunks, the bytes
/// the GPU reads of a streamed resource.
#[derive(Debug, Clone, Copy)]
pub struct StreamedChunks {
    /// `xmem_pager_writeback_ranges_if_unaliased_q(map)`: every store's
    /// place function ends with it, on the resource's map, once the
    /// resource is built. It walks the map's physical chunks and on the
    /// console writes their cache lines back only when the pager's two
    /// windows are one: the title's own point at which those chunks are
    /// final. The map: byte +0 the virtual chunks' count, +1 the physical
    /// chunks', chunks of 24 bytes `{source, destination, size}` from +16,
    /// the physical ones after the virtual ones; a destination is an
    /// address in window A.
    pub place: Function,
    /// `xmem_stream_free_single_chunk_q(address, size, is_physical)`:
    /// gives one chunk's range back to the pager (its address space is
    /// free at once, for the next hand-out).
    pub release: Function,
    /// `xmem_resource_map_release_q(manager, map)`: releases a resource's
    /// chunks, the last first. Chunks under 0x801 bytes go back to the tiny
    /// slab one by one (`release` sees only a slab block that empties),
    /// and a map with a page count at +2 goes back whole
    /// (`xmem_stream_free_resource_map`), neither through `release`.
    pub release_map: Function,
    /// Offsets in the image of the title's globals: window A's base (the
    /// CPU's), the windows' size, window B's base (the GPU's).
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    /// The three functions that write the vertices of a vertex-buffer
    /// editor copy, each `fn(owner, ...)` of at most four integer
    /// arguments: `gbuf_vertex_copy_fill_q`,
    /// `gbuf_vertex_copy_fill_from_editor_q`, `gbuf_vertex_copy_fill_b_q`.
    /// The copy's memory is an allocation in the pager's windows that its
    /// vertex buffer uses in place (made before any vertex is written); the
    /// bytes are final when the function returns, with the copy at
    /// owner +32 and its memory at copy +24.
    pub vertex_copy_fills: [Function; 3],
}

/// The write-combined heap's write windows: where a buffer there is
/// written by the CPU and where it stops being written (`velo_gpu`
/// `wcheap`). `tex_lock` and `gbuf_create_resource`, whose events it hears
/// too, are replaced whole with them inside ([`Pieces`]). The lock (`title_tex_lock`, 64 bytes): +0 the pointer, +0x18
/// the size (four bytes), +0x30 the resource, +0x3C the mode (a byte: 1
/// read, 2 write, 3 read-write, 4 discard, 5 no-overwrite). The buffer
/// (`title_gpu_buffer`): +8 the count (four bytes), +0xC the stride (low 12
/// bits of two bytes), +0x10 mem_flags (two bytes: cpu_kind in bits 0-1,
/// bit 2 memory it owns, & 0x1F80 is 0x980 for a texture), +0x18 the
/// memory.
#[derive(Debug, Clone, Copy)]
pub struct WcHeapWrites {
    /// `gbuf_ring_lock_write(ring, lock) -> bool`: sets the lock's resource
    /// to the ring's member for this frame and mode 2, then jumps to
    /// `tex_lock`. Detoured in diagnostics builds only, for the watched
    /// rings below.
    pub ring_lock: Function,
    /// `tex_unlock(lock)`: the end of every write window; called even when
    /// the lock failed (the caller zeroed the lock).
    pub unlock: Function,
    /// `gbuf_release_parts(parts)`: gives a buffer's memory back (+0x18,
    /// the memory if the buffer owns it, else 0; +0x10 cpu_kind, a byte).
    pub release: Function,
    /// `gbuf_ring_fill(ring, flags, factory) -> bool` (a byte): makes the
    /// ring's two or three members through `factory->make`, synchronously
    /// on the calling thread; every buffer ring makes its members here,
    /// whatever their bind: ring members are told apart by it.
    pub ring_fill: Function,
    /// The functions that make rings whose members are the GPU's from their
    /// creation (each at most three arguments): the ring members with a
    /// GPU-write bind made while one runs on its thread are taken; a write
    /// lock's close sends the whole member up, and shader writes stay on the
    /// card. Each makes its rings through `gbuf_ring_create` and so
    /// `gbuf_ring_fill`, synchronously on its thread:
    /// - `sub_145D158A0(sim)`, the shallow-water simulation's two rings
    ///   (`gbuf_ring_create_rw_q`, two members, bind 0x88): no CPU code
    ///   writes or locks them after their creation; shaders write them and
    ///   read them;
    /// - `gbuf_rtobj_create_instance_rings_q(object)`, the ray-tracing
    ///   scene object's instance rings (+104[i], `gbuf_ring_create_rw_q`):
    ///   the CPU writes whole instance descriptions under the ring lock in
    ///   `rt_MakeBvhRecord_Prebuild`, then in the same `rt_scene_fill` the
    ///   top-level build reads them and `instance_rotation_fixup` rewrites
    ///   them in place, which the frame's resolve programs read; no CPU code
    ///   reads them. It also makes each object's u16 index rings (+120[i],
    ///   bind 8), which are not taken;
    /// - `gbuf_ring_create_rw_uav3_q(ring, count, stride)`, one ring of three
    ///   members, bind 0x88, per call; its only callers make ring
    ///   14AB1A5A8+0x10 (`sub_1415E2A60`, 128 records of 1472 B) and the
    ///   per-view record writer's ring (`sub_14577D1E0`, writer+40, 6976
    ///   records of 164 B). The CPU writes each between a lock and its
    ///   unlock in one render-update run (nodes 44 and 103) or one run of
    ///   graph b (nodes 228 and 235), before the frame that dispatches the
    ///   programs reading it is recorded; programs rewrite +180 of each
    ///   record (`BuildProjDecalTrailProjectionBoxInstances`) or whole
    ///   records below the count (`FarScatter`); no CPU code reads them.
    pub taken_rings: [Function; 4],
    /// The functions that make rings whose members are buffer objects of
    /// the CPU-written class despite a
    /// copy-destination bind (each at most three arguments): the ring
    /// members made while one runs on its thread are in the class, so the
    /// whole member goes up at each close of a write lock on it and nothing
    /// asks the write watch for it. Each makes its ring through
    /// `gbuf_ring_create` and so `gbuf_ring_fill`, synchronously on its
    /// thread:
    /// - `gbuf_rec64_ring_create()`, the rec64 ring (`g_gbuf_rec64_ring`,
    ///   two members of 24,000 x 64 B, bind 0x108, so a resource and a
    ///   state-track slot) and nothing else that reaches
    ///   `gbuf_create_resource`; one caller. The CPU writes a member whole
    ///   from its shadow between `gbuf_ring_lock_write` and `tex_unlock` in
    ///   `gbuf_rec64_ring_upload_shadow`; the ring's other users bind the
    ///   current member's SRV, transition it to the SRV state, or release
    ///   it: no copy or unordered view reaches a member.
    pub object_rings: [Function; 1],
    /// `gbuf_release(buf)`: what a buffer object's destructor calls while
    /// its memory or resource is set; passes `gbuf_release_parts` the
    /// memory only when the buffer allocated it (mem_flags bit 2), so a
    /// buffer on borrowed memory is named here only.
    pub buffer_release: Function,
    /// The rings and the thread state of the open-lock diagnostic.
    pub watched_rings: WatchedRings,
}

/// The two rings whose write lock stays open while the render side
/// records and submits, and what the ring functions read of the calling
/// thread to choose a member (`gbuf_ring_lock_write`, `gbuf_ring_current_index`).
#[derive(Debug, Clone, Copy)]
pub struct WatchedRings {
    /// Offsets in the image of the globals that hold them
    /// (`title_gpu_buffer_ring *`: members +0, flags +0x18, counter +0x20).
    pub rings: &'static [usize],
    /// The thread's flags byte in the title's static TLS block, and the
    /// bits tested: set, the snapshot count is used, else the live one.
    pub thread_flags: usize,
    pub thread_mask: u8,
    /// Offsets of the live game tick count (a dword) and of the pointer to
    /// the snapshot count.
    pub live_counter: usize,
    pub snapshot_counter: usize,
}

/// The title's viewport records (`g_frame_viewports_q`), from which its
/// post-processing pass takes the planes and the field of view it gives
/// its upscaler: the camera of the frame being drawn, for frame generation
/// (`velo_gpu::dlssfg`).
#[derive(Debug, Clone, Copy)]
pub struct Viewports {
    /// Offset in the image of the records, and the size of one.
    pub table: usize,
    pub record: usize,
    /// Offsets in the image of the two indices of the record in use (two
    /// dwords): the first for a thread whose flags have none of
    /// `thread_mask`, the second for the others (the threads that draw).
    pub index: [usize; 2],
    /// The thread's flags in the title's static TLS block.
    pub thread_flags: usize,
    pub thread_mask: u32,
    /// In a record: the camera matrix (sixteen floats: the rows right, up,
    /// back and position in the world), and the near and far distance, the
    /// vertical field of view in degrees and the aspect (four floats).
    pub camera: usize,
    pub perspective: usize,
}

/// The title's two stores of render-target memory sized for the console
/// it sees, each fixed at start and never grown, each ending the title at
/// a break when a set of targets does not fit. Offsets in the image.
#[derive(Debug, Clone, Copy)]
pub struct Capacities {
    /// The write-combined heap's size (memtype 2) in the two rows of
    /// `g_mem_memtype_size_table`, Series S then Series X: the u64 and its
    /// value. `xmem_init_memtype_heaps` commits that much once and gives
    /// it to the heap's allocator (`xmem_extheap_ctor`), which keeps
    /// offsets and lengths as u32: under 4 GiB. Every dedicated render
    /// target, and every buffer and texture made with CPU kind 0 or 1,
    /// draws on it; `xmem_allocator_alloc_or_break` breaks when no free
    /// range fits.
    pub wc_heap: [(usize, u64); 2],
    /// `g_mem_wc_heap_allocator`, that heap's allocator object: +48 the
    /// heap's size, +88 the bytes handed out (what its entry +0x60
    /// returns), +128 the largest allocation made.
    pub wc_heap_allocator: usize,
    /// `xmem_extheap_alloc_vfn(allocator, size, align) -> address` and
    /// `xmem_extheap_free_vfn(allocator, address)`: the two entries of the
    /// allocator's class (the heap's object and the ray-tracing structure
    /// arena's) that every allocation and every free of the heap ends in;
    /// the alloc returns 0 when no range fits, the free takes no size.
    pub wc_heap_alloc: Function,
    pub wc_heap_free: Function,
    /// The alias pool's count of 64 KiB pages, Series S then Series X: the
    /// instruction that loads it (`mov eax, imm32`, `mov esi, imm32`, in
    /// the pool's page allocation called from `rdev_graphics_init_q`), its
    /// opcode byte and the count. The count goes through a 32-bit `shl 16`
    /// to bytes: under 0x10000. `xmem_aliaspool_place_resources_q` breaks
    /// when the most bytes of aliased targets and buffers alive at one
    /// render step pass it.
    pub alias_pages: [(usize, u8, u32); 2],
    /// `g_mem_aliaspool_pages`, the pool's page numbers: a u64 a page, with
    /// room for 0x4000 before the next global.
    pub alias_page_table: usize,
    /// The four instructions that address that table, each `lea reg,
    /// [rip + disp32]` of seven bytes: its offset and its first three
    /// bytes (three in the placer, one in the page allocation). No other
    /// code names the table.
    pub alias_page_table_uses: [(usize, [u8; 3]); 4],
}

/// The title's range allocator with 16-bit node indices (its node array
/// `[+0x908F020]`, 20-byte nodes on two doubly linked lists between a head
/// and a tail sentinel; each slot's 48-byte record at `[+0x908EFF0]` names
/// a node for each of its two ranges), and the race that breaks its lists.
///
/// `slot_ensure(owner, size, slot)` reads a slot's two range sizes with no
/// lock held, then frees and allocates each range through functions that
/// each take the allocator's lock for themselves. Two worker threads that
/// ensure the same slot at once both find it too small and both allocate its
/// node, which links a live node twice; the lists then hold a cycle (a worker
/// walks it forever, the frame never begins and the title's watchdog ends it
/// with a write to 0 at +0x2215C35) or a -1 link. Holding the allocator's own
/// recursive lock across the whole of `slot_ensure` keeps the lists whole.
///
/// Upstream compatibility fix (GPL-3.0-or-later).
#[derive(Debug, Clone, Copy)]
pub struct RangeAllocator {
    /// `slot_ensure(owner, size, slot) -> u64`, whose only caller is `+0x82CD41`.
    pub slot_ensure: Function,
    /// Offsets in the image of the allocator's lock token and of the title's
    /// recursive lock's enter and leave functions.
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
}

/// The title's pick of its upscaler (`VELO_UPSCALER`, `velo_gpu::dlss`).
#[derive(Debug, Clone, Copy)]
pub struct UpscalerMode {
    /// `frame_upscaler_pick_mode() -> u32`: 7 (FidelityFX) when the device
    /// class is 6 (a Series S) and the caps have 0x40, else 6 (the title's
    /// own temporal upscaler). It fills the caps on first use.
    pub pick: Function,
    /// Offset in the image of `g_frame_upscaler_caps` (a byte is enough).
    pub caps: usize,
    /// `frame_upscaler_fsr_render_size(fsr, *width, *height, output width,
    /// output height)`, the FidelityFX object's render size: the output
    /// size times 0.6667 when the device class is 6, times 1.0 otherwise.
    pub render_size: Function,
    /// `frame_reset_cb_output_render_size()`, the frame reset's callback
    /// that sets the output and the render size from the current settings
    /// and the upscaler's answer: the first that makes anything again
    /// (after the one that commits the settings), called only by the
    /// reset.
    pub reset_sizes: Function,
    /// Offset in the image of `g_frame_reset_request`, the byte the
    /// title's settings set to 1 to have the frame reset run.
    pub reset_request: usize,
}

/// The textures the card writes and the title's CPU reads by address
/// (`velo_gpu` `copyback::buffers`): the title functions
/// `apps/velo` `copyback.rs` replaces whole (each with its first
/// instructions, compared before the replacement's jump is written), the
/// query step's call it retargets, the title functions and globals the
/// replacements use, and the points where the diagnostics check judges the
/// water's reads.
#[derive(Debug, Clone, Copy)]
pub struct CopyBack {
    /// `tex_rtgt_cpu_view_init_q(view, rtgt, _)`: a region map's CPU view.
    pub view_init: Function,
    /// `tex_water_query_cpu_views_setup_q(query, slots, f, f, f) -> byte`
    /// (its one caller drops the result).
    pub views_setup: Function,
    /// `tex_water_uav_target_create_cpu_view_q(object, format, width,
    /// height, cpu)`: a water set target with its CPU pointer (+0x10).
    pub target_create: Function,
    /// `tex_water_targets_a_clear_cpu_q()`: set A's ten targets zeroed
    /// through their pointers.
    pub targets_a_clear: Function,
    /// `gctx_copy_from_texture_memory_q(context, item)`: a readback item's
    /// copy into its destination (+0x50).
    pub copy_from_texture: Function,
    /// `tex_readback_item_free_copy_dest_q(item)`: frees +0x50.
    pub free_copy_dest: Function,
    /// `tex_water_query_item_create(item, layout)`: one of the 32 water
    /// query items, with its target (+0x278 the target object, +0x288 its
    /// texture).
    pub query_item_create: Function,
    /// The call of `tex_cpu_address_of_q(memory, resource)` in
    /// `tex_water_query_readback_step_q` (state 3): a query target's address,
    /// read right after.
    pub query_read: CallSite,
    pub calls: CopyBackCalls,
    pub globals: CopyBackGlobals,
    /// The read points the check judges: `tex_water_region_map_sample_q(query,
    /// out, xy)`, whose query holds the views' count at +12 and their CPU
    /// addresses at +24 and +120, 32 bytes apart.
    pub region_sample: Function,
    /// The CPU water query's samplers, which the check judges:
    /// `tex_water_set_b_sample_cpu(kind, cells, count, out)` reads set B's
    /// slot `(slot + 1) % 3` ([`WaterSetB`]); `tex_water_query_sample_set_a_q(entry,
    /// xy, out, out)` reads set A through the CPU pointers in `entry` at
    /// `set_a_pointers` (the current and the previous slot of each of its
    /// three samplers).
    pub set_b_sample: Function,
    pub set_b: WaterSetB,
    pub set_a_sample: Function,
    pub set_a_pointers: &'static [usize],
}

/// A direct call in title code: where it is and its five bytes.
pub use crate::mips::CallSite;
use crate::subrender::SUBRENDER;
use crate::subrender::Subrender;

/// The rain collision volume's height range, read by the height map's
/// build after the next tick may have rewritten it
/// (`velo_hle::rainrange`): where the layer copies it and the two reads
/// it points at the copy.
#[derive(Debug, Clone, Copy)]
pub struct RainHeightRange {
    /// `pass_rain_collision_render_prepare_q(phase) -> byte`, the phase's
    /// vt+0x88, run for every phase at the update/render sync: copies the
    /// phase's view (+32) to the copy its depth draws use (+1984).
    pub prepare: Function,
    /// The two calls of `pass_rain_collision_phase_get()` in
    /// `pass_weathering_heightmap_build`, each followed by one load from
    /// what it returns: the top (`[rax+range_at]`), then the bottom
    /// (`[rax+range_at+4]`). The function's other reads are of the render
    /// index's viewport.
    pub reads: [CallSite; 2],
    /// In the phase object: the top, then the bottom (two floats, world
    /// heights), written only by the phase's update
    /// (`pass_rain_collision_update_view`).
    pub range_at: usize,
}

/// Title functions the copy-back replacements call, by offset in the image.
#[derive(Debug, Clone, Copy)]
pub struct CopyBackCalls {
    /// `d3dx_format_bits_per_element_q(format) -> bits`.
    pub bits_per_element: usize,
    /// `sub_1400063F0() -> thread id` (`GetCurrentThreadId`, zero-extended),
    /// which the title keeps in its TLS block.
    pub thread_id: usize,
    /// `tex_water_uav_target_create_q(object, format, width, height, lifetime,
    /// cpu, _)`.
    pub uav_target_create: usize,
    /// `tex_water_uav_target_create_square_q(object, format, size, lifetime,
    /// bind)`.
    pub uav_target_create_square: usize,
    /// `sub_141FB66C0(buffer, layout)`: one of a query item's two plain
    /// CPU buffers.
    pub query_item_buffer: usize,
    /// The three CPU sampler view fills the query setup calls first:
    /// `tex_cpu_view_fill_watersystemheightmap_q`,
    /// `tex_cpu_view_fill_heightmap_bc7_q`, `tex_cpu_view_fill_rgba8_256x128_q`.
    pub fill_watersystemheightmap: usize,
    pub fill_heightmap_bc7: usize,
    pub fill_rgba8_256x128: usize,
    /// `tex_get_gpu_address(texture) -> address`.
    pub gpu_address: usize,
    /// `gctx_cmdlist_begin(context + list_begin_at)`.
    pub cmdlist_begin: usize,
    /// `j_j_xmem_free_any_allocator_0(memory)`.
    pub free: usize,
}

/// Title globals and offsets the copy-back replacements read.
#[derive(Debug, Clone, Copy)]
pub struct CopyBackGlobals {
    /// `g_tex_region_map_layout_q`: the region views' layout object.
    pub region_map_layout: usize,
    /// The three sampler views the query setup needs filled (their first
    /// qword: the view's address field is tested): `xmmword_147ED03D0`,
    /// `qword_147EC8950`, `xmmword_147ED0410`.
    pub views: [usize; 3],
    /// `qword_147EC8678`: what the setup puts at query+0xD0; and the float
    /// at `qword_14A91D740` it puts at query+0xD8.
    pub query_sampler: usize,
    pub query_scale: usize,
    /// In the graphics context: its command list (`+0x127C8`) and what
    /// `gctx_cmdlist_begin` takes (`+0x12780`).
    pub context_list: usize,
    pub context_begin: usize,
    /// In the calling thread's TLS block 0: the thread id cached (`+0x1438`)
    /// and its flag (`+0x1440`).
    pub tls_thread_id: usize,
    pub tls_thread_id_set: usize,
}

/// Water set B as `tex_water_set_b_sample_cpu` reads it: a ring of three
/// slots of records `{+0x10 CPU pointer, +0x28 CPU pointer, +0x30 written
/// flag}`; the GPU writes slot `[slot]`, the CPU reads `(slot + 1) % 3`.
#[derive(Debug, Clone, Copy)]
pub struct WaterSetB {
    /// Offset in the image of `g_tex_water_set_b_slot`.
    pub slot: usize,
    /// Per kind (0, 1, 2; a kind past 1 reads as 2): offset in the image of
    /// slot 0's first record, the stride of the slots, and the records a
    /// slot has, `record` apart.
    pub kinds: [(usize, usize, usize); 3],
    pub record: usize,
    /// Offsets in a record of its targets' CPU pointers and of its written
    /// flag (1 once the slot's write is recorded).
    pub pointers: [usize; 2],
    pub written: usize,
}

/// The video player's statement that a decoded frame is complete, which
/// the texture events (`velo_gpu` `texevents`) hear for the movie's
/// planes: the decoder writes them through pointers it keeps, with no
/// lock.
#[derive(Debug, Clone, Copy)]
pub struct VideoPlanes {
    /// `tex_bink_writeback_frame_planes(player)`: called at the end of
    /// `tex_bink_decode_frame` after the decode was waited for; it covers
    /// every present plane of the set just decoded (CLWB), and does nothing
    /// unless the player has plane textures of its own and plays. One
    /// argument in rcx.
    pub writeback: Function,
    /// Offsets in the player: a byte that is 0 when the player has plane
    /// textures of its own (1: none, nothing is decoded), the state byte and
    /// its value while playing (the only state in which frames are decoded),
    /// the set just decoded (a dword, Bink's `FrameNum`), and the sets'
    /// planes: plane `p` of set `i` at `sets_at + set_stride * i +
    /// plane_stride * p`, its pointer (window A) at +0 and, present when not
    /// 0, its `Allocate` dword at +8.
    pub no_textures_at: usize,
    pub state_at: usize,
    pub playing: u8,
    pub set_at: usize,
    pub sets_at: usize,
    pub set_stride: usize,
    pub plane_stride: usize,
    /// Sets and planes a set the player has at most.
    pub sets: u32,
    pub planes: u32,
}

/// Mip streaming's decisions, for the diagnostics counts that follow each
/// mip slot (`velo_gpu` `texevents` `mips`). Read in the title's code;
/// a mip slot is named by the u16 at texinfo+6, the index into the slot array.
#[derive(Debug, Clone, Copy)]
pub struct MipCounts {
    /// `tex_mip_job_add_entry_q(job, texinfo, target, prio) -> u32`: adds
    /// one entry to the job, cur = the slot's +13 byte, wanted = r8b
    /// `target` (a level count; more is a load). Returns 0 added, 1 the
    /// job's page budget (job+36) passed, 2 its ring full. Four register
    /// arguments, none on the stack; one caller,
    /// `tex_mip_job_fill_from_requests_q` @0x144F9A598, which sets
    /// `starved` on a 1.
    pub add_entry: Function,
    /// `tex_mip_request_eligible_q(class, slot, job, target, force) -> u8`:
    /// ecx the class key (low 12 bits the class), dx the slot, r8 the job,
    /// r9b the target, the fifth (force) on the stack. Unless force, 0
    /// when `(slot+12 == 0 || n >= target) && job+0x90 >= limits[0]`, or
    /// `job+0x70 >= limits[1]`, or `job+0x74 > limits[2]`, in that order
    /// (n = class word +4 bits 24-26); then 0 when the slot's +10 word is
    /// nonzero and the class has n >= 2 (or n == 1 with more than one
    /// level entry): one job per texture. One caller, the same @0x144F9A4C8.
    pub eligible: Function,
    /// `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi) -> u32`:
    /// lowers the lowest-priority owners' caps one band until the
    /// shortfall (rdx, bytes) is covered, adding what it saves to the i64
    /// at rcx; does nothing for a shortfall of 0. Four register arguments.
    pub lower_caps: Function,
    /// `tex_stream_records_expire_q(map)`: ages every record and releases
    /// the handle of each whose age reached its timeout, through
    /// `release`. One argument.
    pub expire: Function,
    /// `tex_stream_handle_release(&handle)`: a live handle (low 29 bits
    /// nonzero) leaves its owner's band; the handle := 0x80000000. One
    /// argument; called from many sites.
    pub release: Function,
    /// `tex_stream_record_init_q(record, handle, band, ...)`: a stream
    /// record made (seven arguments, three on the stack, the sixth a float).
    pub record_init: Function,
    /// `tex_stream_owner_set_band(owner, band)`: the owner's band (byte
    /// +13 bits 4-6) moves to dl (0..3, 3 the finest; 4 none); returns at
    /// once when it is already that band. Two arguments.
    pub set_band: Function,
    /// Offsets in the image: `g_tex_mip_slots` (a pointer to the 16-byte
    /// slots: +0 texture, +10 load / +11 drop counters, +12 requested,
    /// +13 last queued, +14 resident), `g_tex_mip_class_table` (56-byte
    /// classes), the three job limits (u32 each, 4 apart), and
    /// `g_mem_stream_starved` (byte, set when a job's page budget refused
    /// an entry; cleared once a frame by `xmem_stream_pressure_frame_update_q`).
    /// The texture's `title_tex_desc` is at +0x38 (u16 width, height, u8
    /// format at +7, mip levels at +0xA). Then `g_mem_stream_pressure`
    /// (byte, 1 while frames are starved), `g_mem_stream_pressure_reserve`,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget` (u64 bytes
    /// each), `g_frame_step_ms_q` (u32). Then what scales the stream
    /// distance and the bands (`tex_stream_frame_tick_q`): `view`, the
    /// streaming tick's viewport (f32 field of view, f32 aspect, u32
    /// width); `scales`, four f32 (the projected scale at 3840x2160, the
    /// current viewport's, s = exp2(-mip bias) and s squared); and
    /// `mip_bias`, the samplers' global mip bias the upscaler sets (f32).
    /// `motion`, the streaming motion state: +0x10 the speed (f32), +0x1D
    /// the byte that lets `tex_stream_band_motion_demote_q` lower a rising
    /// band, +0x30 `g_tex_stream_speed_threshold_q` (f32).
    pub slots: usize,
    pub classes: usize,
    pub limits: usize,
    pub starved: usize,
    pub pressure: usize,
    pub reserve: usize,
    pub used: usize,
    pub budget: usize,
    pub step: usize,
    pub view: usize,
    pub scales: usize,
    pub mip_bias: usize,
    pub motion: usize,
}

/// The title's world LOD scale global: the title overwrites it with 1.0 at LOD
/// start-up (+0x1df504d) and 0.0 at subsystem init (+0x5c7c855); the per-frame hold restores the
/// requested scale before the consumer divides by it.
#[derive(Debug, Clone, Copy)]
pub struct LodScale {
    /// Offset in the image of the world LOD scale (f32).
    pub scale: usize,
    /// Offset in the image of the metres global derived from it (f32; never clobbered).
    pub metres: usize,
}

/// The title's settings manager, through which the layer's settings
/// (`crate::settings`) reach it: at every apply of a settings block, and
/// for a change made while the game runs, by the route the title's own
/// changes take.
#[derive(Debug, Clone, Copy)]
pub struct SettingsManager {
    /// `frame_settings_mgr_apply(manager, settings, flag)`: copies a settings
    /// block (0x6F8 bytes) over the manager's current one and applies it. The
    /// only writer of the current block: the boot preset, the pending and the
    /// restart-pending blocks all go through it, the boot one before the
    /// device's frame interval and the game timer's least step are made from
    /// the frame-rate cap.
    pub apply: Function,
    /// `frame_settings_mgr_update(manager)`, the manager's vt+0x18: commits
    /// the pending block when its flag is set (`frame_settings_mgr_commit_pending`,
    /// then `apply`) and clears the flag. One argument; `al` returned.
    pub update: Function,
    /// `frame_settings_mgr_needs_update(manager) -> bool`, the manager's
    /// vt+0x20: the condition of the update's node in a job graph the title
    /// begins every frame. True while the settings file is being read or
    /// written or a pending block waits; in the world neither holds and
    /// the update is not entered.
    pub needs_update: Function,
    /// Offsets in the manager: the current block, the pending block's flag
    /// (a byte, 1 while a pending block waits for the update) and the
    /// restart-pending flag (a byte; while it is 1 the update commits
    /// nothing).
    pub current_at: usize,
    pub pending_flag_at: usize,
    pub restart_flag_at: usize,
    /// The manager's vtable slot of `frame_settings_mgr_set(manager, settings)
    /// -> bool`: nothing when the block equals the current one; else a copy
    /// of it becomes the restart-pending block when a field of the title's
    /// restart list differs (`frame_settings_needs_restart_cmp`), the pending
    /// block otherwise. The title's menu pages change a setting so: a copy
    /// of the current block, the field changed, this call.
    pub set_slot: usize,
}

/// The streaming pager's entry points, which the layer's allocator
/// (`velo_gpu::pager`) replaces whole: every call the rest of the title
/// makes into the pager for memory, and the readback's destination, which
/// decides between a copy and a read in place by the pager's windows. Each
/// `entry` is the function's first whole instructions, compared before the
/// replacement's jump is written over them.
#[derive(Debug, Clone, Copy)]
pub struct StreamPager {
    /// `xmem_pager_init(window_size, pool_size) -> bool`: reserves (or takes
    /// the prereserved) windows, the pool's physical pages, its view and the
    /// pager's copy queue; 0 if window A is already set. Its one caller is
    /// `xmem_pager_init_from_budget`, at the graphics init, after the device.
    pub init: Function,
    /// `xmem_pager_alloc_resource_map(cmds, map) -> bool` and
    /// `xmem_pager_free_resource_map(cmds, map)`, under `g_xmem_pager_lock`;
    /// reached through the stream devices' vfns.
    pub alloc_map: Function,
    pub free_map: Function,
    /// `xmem_pager_span_encode(address, size) -> u64`: a read's destination
    /// as a span of pool pages, 0 for none (the read then names the address).
    pub span_encode: Function,
    /// `xmem_readback_item_alloc_dest_q(item) -> i64`, and the title
    /// functions it calls: the format substitution, the blocks of a
    /// dimension, the bits per element, the getter's make and set, whether
    /// a copy is wanted, `xmem_new16`, the size of a plain texture.
    pub readback_dest: Function,
    pub readback_calls: ReadbackCalls,
    /// `0x20CF700(free_bytes)`: stores `(free_bytes >> 16) as i32` free 64 KiB pages
    /// at `[job + 0x24]`; detoured to clamp to `0x7FFF` when `VELO_STREAM_POOL_12G=1`.
    pub mip_job_alloc: Function,
    /// Offsets in the image of `g_xmem_pager_lock` and the functions that
    /// take and give it.
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget`,
    /// `g_mem_stream_starved`, the used count's peak.
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: ten budgets of eight bytes each,
    /// set with the pool's by `xmem_set_stream_budgets`.
    pub categories: usize,
    /// `g_sys_pause_q`: the title's pause reasons, a byte. Under its own
    /// lock `sys_pause_update_q` counts the pause requests held by kind and
    /// holds bit 0 while one of kind 1 is held, bit 1 while one of kind 2
    /// is; the one site that makes a request of kind 2 is the wait for the
    /// streaming around a point, while some of what it counts there is not
    /// in (`velo_gpu::pager` `STREAMING_PAUSE`). `xmem_stream_pressure_frame_update_q`
    /// breaks into the debugger over a starved pool while the byte is over 1.
    pub pause: usize,
    /// `g_mem_pager_window_A_prereserved` and
    /// `g_mem_pager_window_size_prereserved`: the windows the boot reserved
    /// (`xmem_init_memtype_heaps`), whose size overrides the init's argument.
    pub prereserved: usize,
    pub prereserved_size: usize,
    /// The windows' bases and size.
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
}

/// Title functions `xmem_readback_item_alloc_dest_q` calls, by offset.
#[derive(Debug, Clone, Copy)]
pub struct ReadbackCalls {
    /// `fn(format) -> format`, for formats 20, 40, 55 and 118.
    pub substitute: usize,
    /// `fn(dimension, format, 0) -> blocks`.
    pub blocks: usize,
    /// `d3dx_format_bits_per_element_q(format)`.
    pub bits: usize,
    /// `fn(&block) -> getter` and `fn(item, getter)`.
    pub getter: usize,
    pub set_getter: usize,
    /// `tex_readback_copy_wanted_q(attributes, flags)`.
    pub copy_wanted: usize,
    /// `xmem_new16(size)`.
    pub new16: usize,
    /// `fn(&item.desc) -> bytes`.
    pub plain_size: usize,
}

/// The title's shared tables of views, one per global shader block and
/// frame half (`g_desc_global_tables`): the first bind of a block in a
/// frame runs the block's setter and rewrites every entry of its table,
/// then sets the block's byte in `g_desc_global_table_written`; a bind
/// that finds the byte set binds the table's address alone. Nothing orders
/// the threads that record: each that binds a block before the first has
/// set its byte rewrites the same table, while one that has finished may be
/// recording draws that name it. The console reads the entries when the
/// card runs the draws; we read them when a draw is recorded.
#[derive(Debug, Clone, Copy)]
pub struct GlobalTables {
    /// `desc_global_table_bind_gfx_q(context, block)` and
    /// `desc_global_table_bind_compute_q(context, block)`, two integer
    /// arguments each.
    pub binds: [Function; 2],
    /// Offset in the image of `g_desc_global_table_written`, a byte per
    /// block (bit 0: written this frame), and the number of blocks.
    pub written: usize,
    pub blocks: usize,
}

/// What describes the title's descriptor tables to the layer
/// (`velo_gpu` `tablefill`).
/// A transient table is filled whole by one of two functions and
/// bound right after, in the same call on the same thread; the persistent
/// tables of the global blocks are objects made once at the title's init.
#[derive(Debug, Clone, Copy)]
pub struct DescriptorTables {
    /// `descriptor_table_fill(binding block, layout, table)` (graphics, and
    /// dispatches on a graphics context) and
    /// `cctx_descriptor_table_fill_impl` (async compute), the same
    /// arguments; neither returns a value. Each is reached only through the
    /// jump of its thunk, and writes every entry the layout names into the
    /// table, which nothing writes after.
    pub fills: [Function; 2],
    /// Offset in the image of `g_desc_global_tables`, `count` pointers to
    /// the table objects (null until the title's init makes them, and for
    /// a block whose hash has no layout); of the byte
    /// `desc_global_tables_create_q` sets when it has made them all; in an
    /// object, the layout pointer (its low two bits the root table index)
    /// and the table's address.
    pub objects: usize,
    pub count: usize,
    pub made: usize,
    pub layout_at: usize,
    pub table_at: usize,
}

/// The render phases of a frame: the stretches the title's render thread
/// and its recording workers record one after another, each a numbered
/// kind of work.
#[derive(Debug, Clone, Copy)]
pub struct RenderPhases {
    /// `frame_render_phase_invoke(phase)`: calls a phase's function with
    /// its arguments, on the thread that records the phase into its
    /// contexts; the runner of serial phases and the workers' task
    /// function both go through it, and nothing else does.
    pub invoke: Function,
    /// The offset of the phase's number (32 bits) in the record it is
    /// called with.
    pub id: usize,
    /// Our names for the numbers we know.
    pub names: &'static [(u32, &'static str)],
}

/// The title's statements that a range of its graphics heap (regions R2 to
/// R4) is written, for the heap as a card buffer (`velo_gpu` `heapfeed`).
/// Each function is reached only by direct
/// calls, a function pointer or a jump to its entry, and none has an
/// inlined copy, so a detour at the entry sees every call.
#[derive(Debug, Clone, Copy)]
pub struct HeapEvents {
    /// `xmem_cache_writeback_range(address, len) -> u64`: the only cache
    /// write-back form for R4; [address, address + len) is final at the
    /// call (a len of 0 still writes one line back: empty). The frame
    /// heaps' write-back job calls it with [base, base + bottom cursor) of
    /// heaps 1 to 3 and the whole gpupool region.
    pub writeback: Function,
    /// `frameheap_flip()`: moves each frame heap to its next buffer (new
    /// base, cursors reset). Runs on the update thread at the sync with the
    /// render thread idle; at its entry base and cursors of the ending
    /// frame still stand.
    pub flip: Function,
    /// `frame_gpuqueue_enqueue_lists(batch, ...) -> u64`: the graphics
    /// queue's enqueue. At its entry the pages on the freed chains of the
    /// batch's entries are final. Also the nested enqueue of `kick` and
    /// `end_phase_submit`, on their thread, after the list close and the
    /// trim of the cursor and before anything is posted.
    pub enqueue_lists: Function,
    /// `frame_gpuqueue_enqueue_batch(queue, batch, ...) -> u64`: the compute
    /// queues' enqueue (from the async scheduler); the same chains.
    pub enqueue_batch: Function,
    /// `frame_gpuqueue_discard_batch_items_q(queue, batch) -> u64`: a batch
    /// that is never executed (an async context that recorded nothing): the
    /// pages on its entries' freed chains go back to the free list through
    /// `transient_pages_release_marked_q`, the one release besides the
    /// enqueues'. The same chains as the enqueues; nothing is read there.
    pub discard_batch: Function,
    /// `gctx_kick_q(cmdbuf, &token, ctx) -> u64`: a graphics context's
    /// mid-frame enqueue that keeps its page; closes the list, trims the
    /// cursor, then calls `enqueue_lists` on the same thread.
    pub kick: Function,
    /// `cctx_kick_async_q(cmdbuf, &token, cctx) -> u64`: an async compute
    /// context's enqueue that keeps its page; hands the batch to the async
    /// scheduler, which may enqueue it later on another thread.
    pub kick_async: Function,
    /// `gctx_end_phase_submit(ctx)`: when the context's flag byte at
    /// `submit_flag_at` is 1, closes its lists keeping the page and calls
    /// `enqueue_lists` on the same thread.
    pub end_phase_submit: Function,
    /// The four writers of material constants in the matcb pool (R3), each
    /// `fn(material, ...)`, whose bytes are final at their return:
    /// `gbuf_material_cb_instances_create_q(material)` (every block and the
    /// texture-index table), `gbuf_material_set_cb_param_q(material, u8
    /// param, source, size)` (one block, copy-on-write when stamped),
    /// `gbuf_material_set_texture_index_q(material, slot) -> u64` and
    /// `gbuf_material_rebuild_texture_indices_q(material)` (the table).
    pub material_create: Function,
    pub material_set_param: Function,
    /// `gbuf_material_copy_param_q(material, u8 param, source material, u8
    /// source param)`: a fifth writer. It copies one parameter from another
    /// material; for a constant parameter it writes the parameter's whole
    /// block in place into the pool, whatever the instance's stamp (its
    /// callers write a material they have just made or cloned). The block
    /// is final at its return. (For a texture parameter it goes on into
    /// `gbuf_material_set_texture_index_q`.)
    pub material_copy_param: Function,
    pub material_set_texture: Function,
    pub material_rebuild_textures: Function,
    /// `gbuf_material_bind_instances_q(material, ctx, descriptor)`: binds
    /// the table and the blocks the descriptor names and stamps each named
    /// handle with the frame counter, bound or not; a handle not stamped
    /// since it was written is bound for the first time. Once per draw.
    pub material_bind: Function,
    /// `sub_144EE0570(geometry, record, ..)` (six arguments): writes one
    /// 116-byte ray-tracing hit record at `record`; `*geometry` is the
    /// material, and the record's dword at `hit_table_at` is not 0 when it
    /// names the material's texture-index table (H[n], which it stamps).
    /// Detoured in diagnostics builds only (`velo_gpu` `tableslots`).
    pub hit_record: Function,
    pub hit_table_at: usize,
    /// `gpupool_record48_rebuild_q(set) -> u64`: writes one 48-byte record
    /// of the record pool (R3) when the set's word at `rebuild_at` is
    /// negative at entry; returns the record's index in its low bits.
    pub record_rebuild: Function,
    /// `drawpacket_build(item, model, u8, u32, u8 on the stack) -> u64`:
    /// writes the 92-byte draw record at item `record_at` (heap 1, top
    /// down) after its own write-backs, on every path; nothing writes it
    /// back.
    pub drawpacket_build: Function,
    /// `frameheap_view_finish_fill_items(vis) -> u64`: the first call of a
    /// view's finish job, on a job worker. For the view's entities that are
    /// not culled on the card it stores their instances into the per-LOD
    /// lists of their drawpacket items, which lie in frame heap 5 (R3,
    /// write-combined: no write-back announces them); the view's phases are
    /// recorded only after the job that follows releases the view's
    /// waiters, so at the function's return those lists are final. It ends
    /// in a jump to another function, whose return is its own.
    pub view_finish: Function,
    pub view_items: ViewItems,
    pub frame_heaps: FrameHeapGlobals,
    pub transient: TransientPages,
    pub materials: MaterialInstances,
    pub record_pool: RecordPool,
    /// Offset in the drawpacket item of the 92-byte record's address, and
    /// the record's size.
    pub draw_record_at: usize,
    pub draw_record: usize,
}

/// The instance lists a view's finish job fills on the CPU
/// (`HeapEvents::view_finish`), as the title's structures hold them.
#[derive(Debug, Clone, Copy)]
pub struct ViewItems {
    /// Offset in `vis` of the view's id (an i32).
    pub view_at: usize,
    /// `g_frameheap_view_cpu_instance_lists` (offset in the image): per
    /// view, `list_stride` bytes apart, a u32 count at `count_at` and the
    /// address of the entries at `entries_at`.
    pub lists: usize,
    pub list_stride: usize,
    pub count_at: usize,
    pub entries_at: usize,
    /// An entry's size, and where it holds its entity.
    pub entry: usize,
    pub entry_entity_at: usize,
    /// An entity is passed over when the byte at `skip_at` has `skip_bit`.
    pub skip_at: usize,
    pub skip_bit: u8,
    /// An entity's drawpacket items: a u32 count at `item_count_at`, their
    /// addresses from `items_at`, at most `items_most` stored; an address
    /// of 0 is no item.
    pub item_count_at: usize,
    pub items_at: usize,
    pub items_most: usize,
    /// The u32 of an item that names its view (the bits from `view_shift`
    /// up) and its sub-item (`sub_mask` at `sub_shift`): the finish job
    /// takes the view's item with sub-item 0
    /// (`pass_entity_view_item_find(entity, view, 0)`).
    pub item_key_at: usize,
    pub view_shift: u32,
    pub sub_shift: u32,
    pub sub_mask: u32,
    /// An item's per-LOD lists: `lods` addresses from `lod_lists_at` (0: no
    /// list), each of as many `list_entry`-byte entries as the u32 at
    /// `record_count_at` of the item's draw record
    /// (`HeapEvents::draw_record_at`) says.
    pub lod_lists_at: usize,
    pub lods: usize,
    pub list_entry: usize,
    pub record_count_at: usize,
    /// The frame's instance map, which the finish job asks for the slot of
    /// each listed object whose entity has an item, and asks without an end:
    /// its probe goes on to the next group until it finds the key, so an
    /// object the map does not hold keeps the job (and with it the frame)
    /// turning for ever. Offset in the image of the map's u32 count of
    /// groups (a power of two); its u32 count of entries follows, its
    /// groups' address at `map + 8`. A group is `map_group` bytes: 16
    /// control bytes (the hash's low 7 bits, 0x80 empty), then 16 slots of
    /// 8 bytes whose u32 key comes first.
    pub map: usize,
    pub map_group: usize,
    /// Where an entry holds the object whose key the job asks for (the
    /// entity is at `entry_entity_at`).
    pub entry_object_at: usize,
    /// The object's key: its pool's index is the byte at `pool_at`; the
    /// pools' descriptors are eight bytes apart from `pools` (offset in the
    /// image), each with the pool's base at 0, its u32 stride at
    /// `pool_stride_at` and the address of its u32 generations at
    /// `pool_generations_at`. The key is the object's index in the pool (17
    /// bits), the pool's index (5 bits) above it and the index's
    /// generation shifted left by five in the top ten bits; an entry
    /// without an object has key 0x1FFFF.
    pub pool_at: usize,
    pub pools: usize,
    pub pool_stride_at: usize,
    pub pool_generations_at: usize,
}

/// The frame heaps as the title's globals hold them (offsets in the image),
/// valid once `frameheap_init_layout` has run.
#[derive(Debug, Clone, Copy)]
pub struct FrameHeapGlobals {
    /// `g_frameheap_base`: per heap (index 0 to 5) the current buffer's
    /// base, eight bytes; written only by plain stores (the flip, the
    /// layout).
    pub base: usize,
    /// `g_frameheap_state`: per heap eight bytes, the low dword the bottom
    /// cursor and the high dword the top cursor, both byte offsets from
    /// the base; written only by `lock cmpxchg` and the flip.
    pub state: usize,
    /// `g_frameheap_buffers`: per heap `buffer_slots` buffers of eight
    /// bytes, `buffer_stride` apart; a slot past the heap's count is 0.
    pub buffers: usize,
    pub buffer_stride: usize,
    pub buffer_slots: usize,
    /// Per heap its size in bytes and its count of buffers (u32 each).
    pub sizes: usize,
    pub counts: usize,
    /// The heaps the CPU writes bottom up and the write-back job writes
    /// back (1 to 3, in R4), and the one only the card writes (4, in R3).
    /// Heap 5 (R3) the CPU writes: the instance lists of [`ViewItems`].
    pub written_back: [usize; 3],
    pub cards: [usize; 1],
    /// The gpupool region (in R4): its address and its size in bytes (u64
    /// each), which the write-back job writes back whole.
    pub gpupool: usize,
    pub gpupool_size: usize,
}

/// The transient pool (R2) and what the enqueues read of its pages.
#[derive(Debug, Clone, Copy)]
pub struct TransientPages {
    /// Offsets in the image, written once by `transient_pool_init`:
    /// `g_transient_pool_base` (u64, page 0's address), `g_transient_pool_size`
    /// (u64 bytes), `g_transient_page_count` and `g_transient_page_size`
    /// (u32 each). Page i is [base + i * size, + size).
    pub pool_base: usize,
    pub pool_size: usize,
    pub page_count: usize,
    pub page_size: usize,
    /// In a submit batch: its first entry (a pointer). In an entry: the
    /// next entry and the head of its freed page chain (pointers; both
    /// chains end at 0). In a page record: the next record and the page's
    /// memory.
    pub batch_entries_at: usize,
    pub entry_next_at: usize,
    pub entry_freed_at: usize,
    pub page_next_at: usize,
    pub page_memory_at: usize,
    /// In an entry: the head of the chain of pages first taken while it was
    /// its context's newest entry; in a page record: the next on that chain
    /// (`transient_page_take` links them; the chain ends at 0).
    pub entry_taken_at: usize,
    pub page_next_taken_at: usize,
    /// In a context's page state (`cmdbuf`): the current page record (0
    /// none), the top-down cursor (a pointer) and the bytes left (u32).
    pub page_at: usize,
    pub cursor_at: usize,
    pub left_at: usize,
    /// The granule of the trim before a keep-enqueue: the cursor is lowered
    /// by `min(cursor % trim, bytes left)`.
    pub trim: usize,
    /// In a graphics context: its page state, and the byte
    /// `gctx_end_phase_submit` acts on when it is `submit_flag`.
    pub context_cmdbuf_at: usize,
    pub submit_flag_at: usize,
    pub submit_flag: u8,
}

/// A material's constant instances in the matcb pool. P = *material,
/// S = *P; the handles H at `handles_at` in the material (16 bytes each,
/// `{ptr, stamp}`; 0 none): block i at H[i], the texture-index table at
/// H[n] when the table has slots.
#[derive(Debug, Clone, Copy)]
pub struct MaterialInstances {
    pub handles_at: usize,
    pub handle: usize,
    pub stamp_at: usize,
    /// In S: n, the count of constant blocks (a byte); the pointer to their
    /// sizes (u16 each); the pointer to the parameter table, whose entry
    /// for parameter p (from 1) is at `param_stride * (p - 1)` and holds
    /// its block's index (u16) at `param_block_at`.
    pub block_count_at: usize,
    pub block_sizes_at: usize,
    pub params_at: usize,
    pub param_stride: usize,
    pub param_block_at: usize,
    /// In a parameter's record: its kind (a byte) at `param_kind_at`;
    /// `param_constant` is a constant parameter, whose bytes lie in a block.
    pub param_kind_at: usize,
    pub param_constant: u8,
    /// In P: t, the texture-index table's slots (a byte; 4 bytes each).
    pub table_slots_at: usize,
    pub table_slot: usize,
    /// The title's global `g_desc_view_index_base`: the record of view slot
    /// 0, from which a table's slot numbers count in records.
    pub view_index_base: usize,
    /// In the bind descriptor (bytes): the table's root constant
    /// (`no_root_constant`: none) and its view flag (non-zero: bound as a
    /// view); either names the table. Then the count c of texture indices,
    /// the c indices, the count m of blocks and the m block indices.
    pub bind_root_at: usize,
    pub bind_view_at: usize,
    pub bind_textures_at: usize,
    pub no_root_constant: u8,
}

/// The record pool (R3) as `gpupool_record48_rebuild_q` writes it.
#[derive(Debug, Clone, Copy)]
pub struct RecordPool {
    /// In the set: the word that is negative when a record is to be
    /// written (i64).
    pub rebuild_at: usize,
    /// The bits of the return value that are the record's index.
    pub index_mask: u64,
    /// Offset in the image of the pool's descriptor Q (a pointer); in Q the
    /// records' base (a pointer) and their stride (u32); a record's size.
    pub pool: usize,
    pub records_at: usize,
    pub stride_at: usize,
    pub record: usize,
}

/// TEMPORARY (phone audio): the title's speech functions, detoured in a
/// diagnostics build to log each line played and each change of a speech
/// sound's prepare result (`apps/velo` `hooks.rs` `speech`).
#[derive(Debug, Clone, Copy)]
pub struct Speech {
    /// `aud_speech_line_play_q(line, params) -> byte`: `line+48` points at
    /// the line's description (+0 and +8 its two names, +16 its volume
    /// type), `params+96` the route object's hash, `params+404` the player
    /// index the route set; after it, `line+24` holds the speech sound
    /// (state +532, 6 is dead) and that its owner at +456. 0 is failure.
    pub line_play: Function,
    /// `aud_speech_prepare_sound_q(owner, slot, a3)` and its override
    /// `aud_speech_prepare_with_dsp_q`: 0 ready, 1 pending, 2 failed.
    pub prepare_sound: Function,
    pub prepare_with_dsp: Function,
}

/// The audio mixer's lock leak, and the title's mode without an audio
/// output (`apps/velo` `hooks.rs` `audio_mix_unlock`).
///
/// `aud_mix_output_streams_q(manager, params)` (title+0x526_7720) takes
/// the stream manager's lock (`manager+0`, a recursive lock of the title's)
/// and, when the manager has no output stream (`manager+0x52C` is 0),
/// returns at once without giving it back. It is the engine's vtable
/// +0x80 (`aud_engine_mix_q`, title+0x526_7350), which every engine update
/// (`aud_engine_update_q`, title+0x6D_8DA0, run on a job worker) calls
/// last; the output setup also calls it to prefill, once the streams
/// exist. The manager has no stream when the title's setup of the default
/// playback device failed (`aud_engine_init_devices_q`, title+0x43A_EA20:
/// the endpoint enumeration, then `ISpatialAudioClient` and its render
/// stream, all the host's own COM): the engine then runs in its mode
/// without an output (`aud_engine_set_no_output_q(engine, on)`,
/// title+0x5A6_5430, `engine+0x3CDF9`). Its first update leaves the lock
/// held by the job worker, the audio thread (title+0x1E9_5040) waits for it
/// forever on its next pass, nothing empties the effect command buffers the
/// game thread fills each tick, and the title breaks in
/// `aud_cmdbuf_write_q` (title+0x4DC_BC9D) once one is full, about 15 s in
/// (frame 82). On the console the setup does not fail, so the path is not
/// taken. The early return is pointed at the function's own unlocking
/// exit, which ends the same way otherwise: the title then runs, without
/// sound, and the layer says so when it enters that mode. Whether sound
/// comes back is up to the title: its recovery thread (title+0x1DA_8740)
/// sets the outputs up again on a device change and leaves the mode when
/// the setup had failed at init; entered from the audio loop (no render
/// endpoint), nothing seen leaves it until the title restarts. The mode is
/// also the engine's vtable +0x10, so a virtual call elsewhere would reach
/// the hook too; none was found.
///
/// Seen on one PC on its first runs, with the default playback device's
/// spatial sound never set; after it was set once (Windows Sonic for
/// Headphones, then Off again) the setup succeeded every time. Which call
/// failed is not known.
#[derive(Debug, Clone, Copy)]
pub struct AudioMixUnlock {
    /// Offset in the image of the early return's `je rel32` (after the
    /// lock and `cmp dword [rdi+52Ch], 0`), with its bytes.
    pub rva: usize,
    pub bytes: [u8; 6],
    /// Offset in the image of the function's unlocking exit (`mov rcx,
    /// rdi`, the epilogue, `vzeroupper` and a jump to the unlock; `rdi`
    /// holds the manager from before the lock on), with all its bytes. The
    /// early return's epilogue is the same but for the unlock, so the frame
    /// is as the exit expects it.
    pub tail: usize,
    pub tail_bytes: [u8; 30],
    /// `aud_engine_set_no_output_q(engine, on)`: `on` (dl) 1 when the
    /// title gives up on an output, 0 when it has one again; hooked to say
    /// so, every register kept.
    pub no_output: Function,
}

impl AudioMixUnlock {
    /// The `je rel32` that goes to [`Self::tail`] in place of
    /// [`Self::bytes`]; `None` if the distance does not fit.
    pub fn patched(&self) -> Option<[u8; 6]> {
        let relative = i32::try_from(self.tail as i64 - (self.rva as i64 + 6)).ok()?;
        let mut code = [0x0F, 0x84, 0, 0, 0, 0];
        code[2..].copy_from_slice(&relative.to_le_bytes());
        Some(code)
    }
}

/// The per-partition TLAS create in the title's per-frame scene loop, for `VELO_TLAS_AUDIT=1`.
/// At `site` (`call create`), `rcx` is the create description and `rdx` the scene's partition lists.
#[derive(Debug, Clone, Copy)]
pub struct TlasAudit {
    pub site: usize,
    pub create: usize,
    pub scenes: usize,
    pub scene_count: usize,
    pub scene_stride: usize,
    pub scene_partitions: usize,
}

/// The title's fence wait and its default comparison helper.
#[derive(Debug, Clone, Copy)]
pub struct FenceWait {
    pub wait: Function,
    pub default_compare: usize,
}

/// The hooks of one build.
#[derive(Debug, Clone, Copy)]
pub struct Hooks {
    /// BLAKE3 of the original executable, hex.
    pub blake3: &'static str,
    pub pieces: Option<Pieces>,
    pub streamed: Option<StreamedChunks>,
    pub stream_pager: Option<StreamPager>,
    pub render_phases: Option<RenderPhases>,
    /// `frame_render_phases_create()`: builds every render phase once, in
    /// the session start that follows the start press. Its constructors
    /// create the title's second batch of pipelines, and it ends by
    /// waiting for all its pipeline jobs (`shd_pso_jobs_wait_all`).
    pub render_phases_create: Option<Function>,
    /// `frame_game_state_ingame_tick_q(state)`: one frame of the game in
    /// play, on the title's update thread, called by its state machine
    /// with the state object alone. It runs the tick's job graph (the pads
    /// are read in it, then the game updates), waits for the render thread
    /// and builds the frame's draws. The loading screen does not come
    /// through it.
    pub ingame_tick: Option<Function>,
    /// `frame_post_frame_token(token)`: the render thread, at the start of
    /// each of its frames (`frame_new_gpu_frame_q`, its one caller), posts
    /// the frame's token item to the submit thread. `token` is 0 for a
    /// frame whose record has none: the submit thread then runs the item as
    /// `WaitFrameEventX(origin)`. A record that has its token passes it,
    /// and the item makes no device call.
    pub post_frame_token: Option<Function>,
    pub fence_wait: Option<FenceWait>,
    pub global_tables: Option<GlobalTables>,
    pub descriptor_tables: Option<DescriptorTables>,
    pub wcheap: Option<WcHeapWrites>,
    pub upscaler_mode: Option<UpscalerMode>,
    pub capacities: Option<Capacities>,
    pub range_allocator: Option<RangeAllocator>,
    /// More recording threads than the build's five (`crate::subrender`).
    pub subrender: Option<&'static Subrender>,
    pub viewports: Option<Viewports>,
    /// `xmem_alloc_wc_256_or_break(size) -> address`: a block of ray-tracing structure memory
    /// from the write-combined heap (it calls `xmem_alloc_bvh_q(size, 1)` and breaks on a null
    /// return). Its callers: the structure arena's block (`xmem_bvh_arena_create_q`), each top
    /// level's block (`gbuf_rtobj_create_instance_rings_q`), the cube's and the quad's
    /// (`rt_make_single_geometry_bvh_record_q`). Its entry displaces the frame's allocation and
    /// `mov dl, 1`; the relative call after them cannot be displaced. Detoured with
    /// `bvh_free`, or neither is.
    pub bvh_alloc: Option<Function>,
    /// `xmem_free_bvh(memory)`: gives the memory of a ray-tracing structure back (to the
    /// structure arena when the arena's owns entry says it holds it, else to the
    /// write-combined heap); every caller delays it past the GPU's last use. Its callers are
    /// reached through a jump to it.
    pub bvh_free: Option<Function>,
    /// Offset in the image of `g_mem_bvh_arena_q`: the ray-tracing structure arena, an
    /// allocator object (null before it is made and after the device's end) whose vtable entry
    /// +0x48 takes (this, address) and returns, under a lock of the title's, the size of the
    /// range it handed out there, 0 for an address it did not hand out, and entry +0xC0 (this,
    /// address) whether the address lies in its block (`velo_gpu::bvh`).
    pub bvh_arena: Option<usize>,
    /// Offset in the image of `g_mem_bvh_alloc_fail_count_q`: two qwords counting the title's
    /// failed allocations of structure memory (read by diagnostics builds).
    pub bvh_alloc_fail: Option<usize>,
    /// `desc_view_pool_free(slot)`: gives a slot of the view heap's pool of
    /// single views back by storing the free list's link into the first
    /// dword of the slot's 32-byte record; no device call. The only writer
    /// of the free list besides the pool's init and its alloc; its callers
    /// reach it through a jump and a tail call.
    pub view_pool_free: Option<Function>,
    /// `tex_stream_band_from_thresholds(d2, thresholds, n, scale) -> band`
    /// (xmm0, rdx, r8d, xmm3; the band in eax): the first `i` below `n`
    /// with `thresholds[i] > d2 * scale` (an unordered compare is not
    /// above), else `n`, through the byte table {3, 2, 1, 0, 0, 0, 0, 0}.
    /// A leaf, and the one place every streamed texture's band is chosen:
    /// its five callers are the entity, sized, type-2 and drawable request
    /// paths, which cap the result by the view afterwards.
    /// Replaced whole (`apps/velo` `hooks.rs`
    /// `stream_band`).
    pub stream_band: Option<Function>,
    pub settings: Option<SettingsManager>,
    /// World LOD scale global held every frame (`velo_hle::settings::lod_scale_once`).
    pub lod_scale: Option<LodScale>,
    pub copy_back: Option<CopyBack>,
    pub mip_counts: Option<MipCounts>,
    pub video_planes: Option<VideoPlanes>,
    pub heap_events: Option<HeapEvents>,
    pub rain_height_range: Option<RainHeightRange>,
    pub speech: Option<Speech>,
    pub audio_mix_unlock: Option<AudioMixUnlock>,
    pub first_person: Option<FirstPerson>,
    /// Upstream community patch (GPL-3.0):
    /// the jump to where the title turns the last frame's camera towards
    /// this one when the turn between them is above a rate (~330 deg/s)
    /// times the frame's time. Motion vectors are derived from that clamped
    /// camera, so fast turns produce far too short motion vectors and cause
    /// upscaler/FG ghosting and character breakup. NOPed so fast turns keep
    /// accurate motion vectors.
    pub turn_limit: Option<Load>,
    /// The title's startup store that turns on dynamic BLAS compaction (`[0x840d8b1]`), with its
    /// neighbours checked; `new` makes that one store a nop of its length under `VELO_GUT_DYN_COMPACTION=1`.
    pub dyn_compaction: Option<Load>,
    pub tlas_audit: Option<TlasAudit>,
    pub letterbox: Option<Letterbox>,
    /// The aim and high-speed spotmeter vignette blocks (`apps/velo` `hooks::aim_vignette`).
    pub aim_vignette: Option<AimVignette>,
    pub weather: Option<Weather>,
    pub job_pool: Option<JobPool>,
    pub record_pools: Option<RecordPools>,
    pub pool_full: Option<PoolFull>,
    pub veh_free_list: Option<VehFreeList>,
    pub spin_fixes: Option<SpinFixes>,
    pub frame_ring: Option<FrameRing>,
    /// Offsets in the image of `mov r8d, 10h` (`41 B8 10 00 00 00`), the
    /// alignment each function that uploads a constant buffer passes to
    /// the transient pool's allocator for it: the deferred uploads
    /// (`gctx_upload_cbv_slot_impl`, `cctx_upload_cbv_slot_impl_q`), the
    /// immediate ones (`gctx_upload_cbv_now_impl`,
    /// `cctx_upload_cbv_now_impl`) and the ranges the caller fills
    /// (`gctx_fill_cbv_now_impl`, `cctx_fill_cbv_now_impl`). The
    /// allocator aligns from the pool's base, top down, and nothing else
    /// reads the alignment: the view's size is rounded by other code, no
    /// two allocations are taken to be adjacent, and a page that fills
    /// earlier is followed by a new one. With 100h the constants lie on
    /// 256 bytes, which a constant buffer view on the PC must.
    pub constant_alignments: &'static [usize],
}

/// Hot spinlock, MPMC job-queue pop, and transient-heap contention fixes
/// (`VELO_TTAS_SPINFIX` / `W5-TTAS-SPINFIX`, default OFF).
#[derive(Debug, Clone, Copy)]
pub struct SpinFixes {
    /// `sysCriticalSectionToken::Lock` (`0x4B40`): global recursive critical
    /// section with a raw 1,000-iteration `LOCK CMPXCHG` spinloop.
    pub critical_lock: Function,
    /// Slow waiter helper (`0xA7_C330`) called once spin budget expires.
    pub critical_slow_wait: usize,
    /// `GetCurrentThreadId` IAT thunk (`0x10D_65A0`) and TLS cache offset (`0x1454`).
    pub get_current_tid: usize,
    pub tls_tid_at: usize,
    /// Bounded 2048-slot MPMC job-queue pop (`0x4D9_DA60`) missing `PAUSE` on retries.
    pub mpmc_pop: Function,
    /// `g_frameheap` bump allocator (`0x3_1E30`) running 64-bit `DIV` GCD/modulo loops.
    pub frameheap_alloc: Function,
    pub frameheap_align_table: usize,
    pub frameheap_bias: usize,
    pub frameheap_base: usize,
    pub frameheap_buffers: usize,
    pub frameheap_buffer_stride: usize,
    pub frameheap_state: usize,
}

/// Opt-in boot-time override for the transient frame ring
/// (`VELO_FRAME_RING_PAGES` and `VELO_FRAME_RING_PAGE_KB`, default OFF).
///
/// Before calling `FUN_142478440` (`rdev_graphics_init_q`), the title copies
/// its `0x1e8`-byte graphics init block into `DAT_14a9437b8` with stock
/// transient page size `0x20000` (128 KiB) at `0xA94_3910` and stock page
/// count `0xD8` (216) at `0xA94_3914` (`27 MiB` total). Inside
/// `FUN_142478440`, `0x247_846A` propagates `page_size` to `DAT_14a9439a0`,
/// `FUN_145c5ff00` rounds `page_size` to 64 KiB and allocates the transient
/// slab, `FUN_14247ac20` (`transient_pool_init`) initializes `0x75DF1B8..D0`
/// using a 32-bit `page_size * page_count` multiply, and `FUN_14161cef0`
/// creates `page_count` direct and `page_count` compute command allocators.
///
/// The per-context quota word (`*(u32**)(ctx + 0x12198)` in `0x49b0`,
/// `0x31b90`, `0x4deb640`, `0x55cc030`, `0x57300`, `0x94460`, `0x2483f40`)
/// packs `quota` (bits 0..7), `used` (bits 8..15), and `borrowed`
/// (bits 16..23) into 8-bit fields, imposing a hard ceiling of `255` pages.
#[derive(Debug, Clone, Copy)]
pub struct FrameRing {
    /// `FUN_142478440() -> u64` (`rdev_graphics_init_q`).
    pub graphics_init: Function,
    /// Anchor inside `FUN_142478440` (`0x247_8465`: `call 0x145caba60; mov eax, [page_size]`).
    pub anchor_rva: usize,
    pub anchor_bytes: &'static [u8],
    /// `DAT_14a943910` (u32 transient page size in bytes; stock `0x20000`, fallback `0x40000`).
    pub page_size: usize,
    /// `DAT_14a943914` (u32 transient page count; stock `0xD8` = 216, fallback `0x20` = 32).
    pub page_count: usize,
}

const HOOKS: &[Hooks] = &[Hooks {
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    fence_wait: Some(FenceWait {
        wait: Function {
            rva: 0x4FB_0AD0,
            entry: &[
                0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83,
                0xEC, 0x58,
            ],
            rip_relative: &[],
        },
        default_compare: 0x10_A330,
    }),
    constant_alignments: &[
        0x4D9_F530, 0x4EE_CCD0, 0x3_78DD, 0x4_C11D, 0x248_D6ED, 0x248_D79D,
    ],
    pieces: Some(Pieces {
        create: Function {
            rva: 0x006_DC20,
            // Three pushes.
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        lock: Function {
            rva: 0x512_1690,
            // Three pushes.
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        graphics_root_view: Function {
            rva: 0x4F8_0240,
            // Three pushes and the frame's allocation.
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        compute_root_view: Function {
            rva: 0x248_FF90,
            // The load of window A's base, RIP-relative.
            entry: &[0x4C, 0x8B, 0x0D, 0x29, 0xDB, 0x98, 0x07],
            rip_relative: &[3],
        },
        bvh_geometry: Function {
            rva: 0x4EE_0430,
            // Three pushes.
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        uav_alias: Function {
            rva: 0x06E_B570,
            // Four pushes.
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        loads: &[
            // sub_140033CC0, twice.
            Load {
                rva: 0x003_3EF9,
                old: &[0x48, 0x8B, 0x50, 0x18],
                new: &[0x48, 0x8B, 0x50, 0x38],
            },
            Load {
                rva: 0x003_433E,
                old: &[0x49, 0x8B, 0x51, 0x18],
                new: &[0x49, 0x8B, 0x51, 0x38],
            },
            // sub_1409D3540.
            Load {
                rva: 0x09D_3995,
                old: &[0x48, 0x8B, 0x50, 0x18],
                new: &[0x48, 0x8B, 0x50, 0x38],
            },
            // xmem_vglass_draw_vertex_copy_q.
            Load {
                rva: 0x0EF_5F6F,
                old: &[0x48, 0x8B, 0x50, 0x18],
                new: &[0x48, 0x8B, 0x50, 0x38],
            },
            // sub_14141F930.
            Load {
                rva: 0x142_01C5,
                old: &[0x48, 0x8B, 0x56, 0x18],
                new: &[0x48, 0x8B, 0x56, 0x38],
            },
            // sub_1439DAA00.
            Load {
                rva: 0x39D_B069,
                old: &[0x49, 0x8B, 0x57, 0x18],
                new: &[0x49, 0x8B, 0x57, 0x38],
            },
            // xmem_vglass_entry_draw_vertex_copy_q.
            Load {
                rva: 0x39D_B2F6,
                old: &[0x48, 0x8B, 0x57, 0x18],
                new: &[0x48, 0x8B, 0x57, 0x38],
            },
            // gbuf_thread_ring_draw_all_q.
            Load {
                rva: 0x3A0_0EFC,
                old: &[0x48, 0x8B, 0x50, 0x18],
                new: &[0x48, 0x8B, 0x50, 0x38],
            },
            // pass_geom_draw_vb_override_q (displacement at +4).
            Load {
                rva: 0x43C_5937,
                old: &[0x49, 0x8B, 0x54, 0x24, 0x18],
                new: &[0x49, 0x8B, 0x54, 0x24, 0x38],
            },
            // gctx_bind_vpull_vb_and_ib_q.
            Load {
                rva: 0x4B9_5C27,
                old: &[0x48, 0x8B, 0x57, 0x18],
                new: &[0x48, 0x8B, 0x57, 0x38],
            },
            // pass_vfxvbuffer_draw_geom_cb.
            Load {
                rva: 0x4E9_6CBB,
                old: &[0x48, 0x8B, 0x50, 0x18],
                new: &[0x48, 0x8B, 0x50, 0x38],
            },
            // sub_144F80120.
            Load {
                rva: 0x4F8_01C6,
                old: &[0x48, 0x8B, 0x50, 0x18],
                new: &[0x48, 0x8B, 0x50, 0x38],
            },
            // The compute setter's one caller.
            Load {
                rva: 0x325_A33B,
                old: &[0x48, 0x8B, 0x50, 0x18],
                new: &[0x48, 0x8B, 0x50, 0x38],
            },
        ],
        calls: PiecesCalls {
            alloc_gpu_memory: 0x247_4690,
            free_gpu_memory: 0x010_86B0,
            wants_d3d_resource: 0x55A_C2B0,
            check_hresult: 0x4E9_B660,
            view_pool_alloc: 0x006_DE60,
            transient_page_release: 0x4DA_9F50,
            plane_layout: 0x512_1980,
            bits_per_element: 0x4D9_F3C0,
            new_rw: 0x06E_BAA0,
            alias_make_views: 0x06E_B6B0,
            alias_views_release: 0x119_0230,
            buffer_release: 0x4FA_F600,
        },
        globals: PiecesGlobals {
            device: 0x75D_F048,
            device_main: 0x875_9D00,
            resource_iid: 0x63F_A690,
            buffer_desc: 0x615_C080,
            window_a: 0x9E1_DAC0,
            window_size: 0x9E1_DAC8,
            window_b: 0x9E1_DAD0,
            placed_vtable: 0x61E_0350,
            vertex_vtable: 0x65F_6FB0,
        },
        graphics_address_at: 0xDA40,
        graphics_size_at: 0xDA60,
        graphics_dirty_at: 0x24,
        graphics_page_at: 0x4_7A00,
        compute_address_at: 0xDAC0,
        compute_size_at: 0xDAE0,
        compute_dirty_at: 0x1_252C,
    }),
    streamed: Some(StreamedChunks {
        place: Function {
            rva: 0x50F_75C0,
            // The load of window A's base, RIP-relative (then the compare
            // with window B's, a short branch and a return).
            entry: &[0x48, 0x8B, 0x05, 0xF9, 0x64, 0xD2, 0x04],
            rip_relative: &[3],
        },
        release: Function {
            rva: 0x4F8_EB60,
            // The frame's allocation.
            entry: &[0x48, 0x81, 0xEC, 0x98, 0x00, 0x00, 0x00],
            rip_relative: &[],
        },
        release_map: Function {
            rva: 0x4F8_EA40,
            // Five pushes.
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        window_a: 0x9E1_DAC0,
        window_size: 0x9E1_DAC8,
        window_b: 0x9E1_DAD0,
        // Each begins with four pushes (r15, r14, r13, r12).
        vertex_copy_fills: [
            Function {
                rva: 0x9B_1CC0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0xF8_33E0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0x336_1680,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
        ],
    }),
    stream_pager: Some(StreamPager {
        // Four pushes (r15, r14, r13, r12).
        init: Function {
            rva: 0x1E6_C110,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            rip_relative: &[],
        },
        // Four pushes (r14, rsi, rdi, rbx).
        alloc_map: Function {
            rva: 0x14_C640,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        // Three pushes (r15, r14, r13).
        free_map: Function {
            rva: 0x4F8_ED40,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // Four pushes (r14, rsi, rdi, rbx).
        span_encode: Function {
            rva: 0x4FF_D920,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        // Six pushes (r15, r14, rsi, rdi, rbp, rbx).
        readback_dest: Function {
            rva: 0x97_99E0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        readback_calls: ReadbackCalls {
            substitute: 0x248_4B20,
            blocks: 0x515_1F10,
            bits: 0x4D9_F3C0,
            getter: 0x97_9BC0,
            set_getter: 0x19_C380,
            copy_wanted: 0x4F6_68F0,
            new16: 0x4F9_7130,
            plain_size: 0x97_9820,
        },
        // `push rsi`, `push rdi`, `sub rsp, 28h`, `mov rdi, rcx` (0x20CF700).
        mip_job_alloc: Function {
            rva: 0x20C_F700,
            entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCF],
            rip_relative: &[],
        },
        lock: 0x71B_FAD8,
        lock_fn: 0x4B40,
        unlock_fn: 0x4D9_DAB0,
        used: 0x98D_26D8,
        budget: 0x9C3_E060,
        starved: 0x98D_26D0,
        peak: 0x75D_DB98,
        categories: 0x98D_26E0,
        // `sys_pause_update_q` at title+0x22264D0 (`or`/`and` of the byte at
        // +0x2226990/+0x22269A0); the kind 2 request at +0x23D5232.
        pause: 0x744_6278,
        prereserved: 0x71B_F970,
        prereserved_size: 0x71B_F980,
        window_a: 0x9E1_DAC0,
        window_size: 0x9E1_DAC8,
        window_b: 0x9E1_DAD0,
    }),
    // `push r15`, `push r14`, `push rsi`, `push rdi`; `push rbx` and
    // `sub rsp, 40h` follow.
    render_phases_create: Some(Function {
        rva: 0x1D8_7EF0,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57],
        rip_relative: &[],
    }),
    // `push rsi`, `sub rsp, 30h`; `mov rsi, rcx` and a call follow.
    ingame_tick: Some(Function {
        rva: 0x81_2620,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x30],
        rip_relative: &[],
    }),
    // `sub rsp, 58h`, `mov rax, cs:g_frame_index`.
    post_frame_token: Some(Function {
        rva: 0x248_44D0,
        entry: &[
            0x48, 0x83, 0xEC, 0x58, 0x48, 0x8B, 0x05, 0x2D, 0x9E, 0x86, 0x04,
        ],
        rip_relative: &[7],
    }),
    render_phases: Some(RenderPhases {
        // Two loads from the record (`mov edx, [rcx+18h]`, `mov rax,
        // [rcx+8]`); a third and a jump follow.
        invoke: Function {
            rva: 0x43C_3890,
            entry: &[0x8B, 0x51, 0x18, 0x48, 0x8B, 0x41, 0x08],
            rip_relative: &[],
        },
        id: 0x1C,
        names: &[
            (1, "lighting"),
            (2, "radar"),
            (6, "video"),
            (7, "script"),
            (9, "trees"),
            (10, "scene"),
            (11, "scene, water"),
            (15, "scene, post effects"),
            (17, "water surface"),
            (18, "reflection map"),
            (19, "indirect lighting"),
            (21, "paraboloid shadows"),
            (22, "cascade shadows"),
            (23, "cascade shadows 0"),
            (24, "cascade shadows 1"),
            (25, "cascade shadows 2"),
            (26, "cascade shadows 3"),
            (29, "phone"),
            (30, "hud"),
            (31, "front end"),
            (32, "preamble"),
            (33, "terrain virtual texture"),
            (34, "height map"),
            (35, "g-buffer"),
            (38, "ped damage"),
            (40, "rain update"),
            (41, "rain collision map"),
            (43, "mirror reflection"),
            (44, "trail map"),
            (45, "meshlet flush"),
            (46, "ray-traced local shadows"),
            (47, "ray-traced directional shadows"),
            (48, "hair cascade shadows"),
            (59, "lens distortion"),
            (62, "begin of the frame's draws"),
            (64, "end of the frame's draws"),
            (65, "g-buffer, depth prepass"),
            (66, "g-buffer, first"),
            (69, "g-buffer, batch lod"),
            (70, "g-buffer, lod"),
            (73, "g-buffer, cutout"),
            (74, "g-buffer, decals"),
            (76, "g-buffer, trees"),
            (77, "g-buffer, grass"),
            (79, "g-buffer, hair"),
            (82, "g-buffer, last"),
        ],
    }),
    global_tables: Some(GlobalTables {
        // Each begins with four pushes (r15, r14, r13, r12).
        binds: [
            Function {
                rva: 0x4D_5880,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0x10_2830,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
        ],
        written: 0x765_1190,
        blocks: 62,
    }),
    descriptor_tables: Some(DescriptorTables {
        // Each begins with eight pushes and the frame's allocation; the
        // first four pushes (r15, r14, r13, r12) are displaced.
        fills: [
            Function {
                rva: 0x4D9_EFD0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0x4EE_C8E0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
        ],
        objects: 0x765_0D90,
        count: 124,
        made: 0x765_118C,
        layout_at: 8,
        table_at: 0x10,
    }),
    wcheap: Some(WcHeapWrites {
        ring_lock: Function {
            rva: 0x512_1550,
            // Three pushes and the frame's allocation.
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        unlock: Function {
            rva: 0x4E8_ABE0,
            // The lock kept in r8, the load of its unmap resource.
            entry: &[0x49, 0x89, 0xC8, 0x48, 0x8B, 0x49, 0x10],
            rip_relative: &[],
        },
        release: Function {
            rva: 0x4FA_FE10,
            // A push and the frame's allocation.
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        ring_fill: Function {
            rva: 0x249_59D0,
            // Three pushes.
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
            rip_relative: &[],
        },
        taken_rings: [
            Function {
                rva: 0x5D1_58A0,
                // Three pushes and the frame's allocation.
                entry: &[0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0x80, 0x00, 0x00, 0x00],
                rip_relative: &[],
            },
            Function {
                rva: 0x22_C990,
                // Four pushes (r15, r14, r13, r12).
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            Function {
                rva: 0x15E_1170,
                // Three pushes and the frame's allocation.
                entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60],
                rip_relative: &[],
            },
            // `gbuf_ring_1498FB580_create`: ring 1498FB580's three members
            // and nothing else; one caller. Its window opens in the game
            // tick and closes before the frame that names the member is
            // recorded.
            Function {
                rva: 0xCB_C970,
                // Three pushes and the frame's allocation.
                entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x50],
                rip_relative: &[],
            },
        ],
        object_rings: [
            // `gbuf_rec64_ring_create`: the rec64 ring's two members.
            Function {
                rva: 0xCB_BFE0,
                // Two pushes and the frame's allocation.
                entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x58],
                rip_relative: &[],
            },
        ],
        buffer_release: Function {
            rva: 0x4FA_FDB0,
            // A push and the frame's allocation.
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x40],
            rip_relative: &[],
        },
        watched_rings: WatchedRings {
            // ymmword_147BE0328 (per-entity slots), g_gbuf_ring_14AB56208_q
            // (fire voxel records).
            rings: &[0x7BE_0328, 0xAB5_6208],
            thread_flags: 0x12D8,
            thread_mask: 6,
            // g_frame_game_tick_count, g_frame_tick_count_render_ptr.
            live_counter: 0xABC_E29C,
            snapshot_counter: 0xABC_E2A8,
        },
    }),
    viewports: Some(Viewports {
        // g_frame_viewports_q; g_frame_render_thread +0x58 and +0x5C, as
        // pass_postfx_chain_q picks between them.
        table: 0xA94_BBB0,
        record: 0x730,
        index: [0xA21_0D10, 0xA21_0D14],
        thread_flags: 0x12D8,
        thread_mask: 0x26,
        camera: 0xC0,
        perspective: 0x6D0,
    }),
    subrender: Some(&SUBRENDER),
    capacities: Some(Capacities {
        wc_heap: [(0x618_6268, 0x4FD0_0000), (0x618_62B8, 0x8970_0000)],
        wc_heap_allocator: 0x71C_2808,
        // Four pushes and the frame's allocation.
        wc_heap_alloc: Function {
            rva: 0x221_A620,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        // Three pushes and the frame's allocation.
        wc_heap_free: Function {
            rva: 0x53E_A000,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        alias_pages: [(0x1D4_88AC, 0xB8, 0x1290), (0x1D4_88B1, 0xBE, 0x2C60)],
        alias_page_table: 0x75E_AEE0,
        alias_page_table_uses: [
            (0x247_3FA1, [0x4C, 0x8D, 0x1D]),
            (0x247_4079, [0x4C, 0x8D, 0x1D]),
            (0x247_40EC, [0x4C, 0x8D, 0x1D]),
            (0x5EB_278D, [0x4C, 0x8D, 0x05]),
        ],
    }),
    range_allocator: Some(RangeAllocator {
        // push rsi; push rdi; push rbp; push rbx; sub rsp, 28h.
        slot_ensure: Function {
            rva: 0xBC_0380,
            entry: &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        lock: 0x76B_8E70,
        lock_fn: 0x4B40,
        unlock_fn: 0x4D9_DAB0,
    }),
    upscaler_mode: Some(UpscalerMode {
        pick: Function {
            rva: 0x7E_93F0,
            // The frame's allocation and the compare of the caps' guard
            // byte, RIP-relative (an 8-bit immediate after it).
            entry: &[
                0x48, 0x83, 0xEC, 0x28, 0x80, 0x3D, 0x6D, 0xF0, 0x3A, 0x07, 0x00,
            ],
            rip_relative: &[6],
        },
        caps: 0x7B9_846C,
        render_size: Function {
            rva: 0x28E_F680,
            // push r14, rsi, rdi, rbx.
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        reset_sizes: Function {
            rva: 0x261_92A0,
            // push rsi; sub rsp, 0x210.
            entry: &[0x56, 0x48, 0x81, 0xEC, 0x10, 0x02, 0x00, 0x00],
            rip_relative: &[],
        },
        reset_request: 0x75D_E420,
    }),
    // sub rsp, 28h; mov dl, 1.
    bvh_alloc: Some(Function {
        rva: 0x56A_BF90,
        entry: &[0x48, 0x83, 0xEC, 0x28, 0xB2, 0x01],
        rip_relative: &[],
    }),
    // A push and the frame's allocation.
    bvh_free: Some(Function {
        rva: 0xBF_AFB0,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    }),
    bvh_arena: Some(0x842_0808),
    bvh_alloc_fail: Some(0x840_DB20),
    // mov rax, rcx; sub rax, [the pool's base], RIP-relative.
    view_pool_free: Some(Function {
        rva: 0x4FB_0580,
        entry: &[0x48, 0x89, 0xC8, 0x48, 0x2B, 0x05, 0x5E, 0x6F, 0x63, 0x02],
        rip_relative: &[6],
    }),
    // test r8d, r8d; jz short (compared only: the function is replaced, not
    // run).
    stream_band: Some(Function {
        rva: 0x4F5_0520,
        entry: &[0x45, 0x85, 0xC0, 0x74, 0x2C],
        rip_relative: &[],
    }),
    settings: Some(SettingsManager {
        apply: Function {
            rva: 0x1D7_0C40,
            // push r15, r14, r13, r12, rsi, rdi, rbp, rbx.
            entry: &[
                0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
            ],
            rip_relative: &[],
        },
        // push rsi; sub rsp, 20h.
        update: Function {
            rva: 0xCA_B420,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        // mov edx, [rcx+840h]; mov al, 1.
        needs_update: Function {
            rva: 0x4F_6C90,
            entry: &[0x8B, 0x91, 0x40, 0x08, 0x00, 0x00, 0xB0, 0x01],
            rip_relative: &[],
        },
        current_at: 0x848,
        pending_flag_at: 0x2488,
        restart_flag_at: 0x248B,
        set_slot: 0x40,
    }),
    lod_scale: Some(LodScale {
        scale: 0x0A15_E200,
        metres: 0x06B5_20B0,
    }),
    copy_back: Some(CopyBack {
        // push rsi, rdi, rbx; sub rsp, 20h.
        view_init: Function {
            rva: 0x1FE_2E30,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        // push r15, r14, rsi, rdi, rbp, rbx.
        views_setup: Function {
            rva: 0x4F4_1850,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        // push rsi, rdi; sub rsp, 38h.
        target_create: Function {
            rva: 0x291_3410,
            entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38],
            rip_relative: &[],
        },
        // sub rsp, 28h; movsxd rax, [rip+disp] (never run again: its
        // displacement needs no fixing).
        targets_a_clear: Function {
            rva: 0x5EB_EA10,
            entry: &[
                0x48, 0x83, 0xEC, 0x28, 0x48, 0x63, 0x05, 0xBD, 0x57, 0x7F, 0x01,
            ],
            rip_relative: &[],
        },
        // push rsi, rdi, rbx; sub rsp, 30h.
        copy_from_texture: Function {
            rva: 0x97_9650,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30],
            rip_relative: &[],
        },
        // push rsi; sub rsp, 20h.
        free_copy_dest: Function {
            rva: 0x1F7_9130,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        // push rsi, rdi, rbx; sub rsp, 30h.
        query_item_create: Function {
            rva: 0x292_60E0,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30],
            rip_relative: &[],
        },
        query_read: CallSite {
            rva: 0x149_1356,
            bytes: [0xE8, 0xE5, 0x15, 0xB4, 0x03],
        },
        calls: CopyBackCalls {
            bits_per_element: 0x4D9_F3C0,
            thread_id: 0x63F0,
            uav_target_create: 0x291_34E0,
            uav_target_create_square: 0x291_34B0,
            query_item_buffer: 0x1FB_66C0,
            fill_watersystemheightmap: 0xB_4760,
            fill_heightmap_bc7: 0xB_46E0,
            fill_rgba8_256x128: 0xB_4670,
            gpu_address: 0x4EC_C8F0,
            cmdlist_begin: 0x18_8430,
            free: 0x4D9_C130,
        },
        globals: CopyBackGlobals {
            region_map_layout: 0x7EC_8940,
            views: [0x7ED_03D0, 0x7EC_8950, 0x7ED_0410],
            query_sampler: 0x7EC_8678,
            query_scale: 0xA91_D740,
            context_list: 0x1_27C8,
            context_begin: 0x1_2780,
            tls_thread_id: 0x1438,
            tls_thread_id_set: 0x1440,
        },
        // push r15, r14, r13, r12.
        region_sample: Function {
            rva: 0x51D_CFF0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            rip_relative: &[],
        },
        // push r14, rsi, rdi, rbp, rbx.
        set_b_sample: Function {
            rva: 0x4_7640,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        set_b: WaterSetB {
            slot: 0x7B9_9A38,
            kinds: [
                (0x7B9_96B0, 0x40, 1),
                (0x7B9_9770, 0x78, 2),
                (0x7B9_98D8, 0x40, 1),
            ],
            record: 0x38,
            pointers: [0x10, 0x28],
            written: 0x30,
        },
        // push r15, r14, r13.
        set_a_sample: Function {
            rva: 0x124_E100,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        set_a_pointers: &[0x20, 0x38, 0x60, 0x78, 0xA0, 0xB8],
    }),
    mip_counts: Some(MipCounts {
        // push r15, r14, r13.
        add_entry: Function {
            rva: 0xF_CFB0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push rsi; push rdi; and ecx, 0FFFh.
        eligible: Function {
            rva: 0xF_CF00,
            entry: &[0x56, 0x57, 0x81, 0xE1, 0xFF, 0x0F, 0x00, 0x00],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        lower_caps: Function {
            rva: 0x3E4_5000,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        expire: Function {
            rva: 0x4E4_63F0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push rsi; sub rsp, 20h.
        release: Function {
            rva: 0x4E3_AF50,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        // push r14, rsi, rdi, rbp.
        record_init: Function {
            rva: 0x51A_C1F0,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, rsi, rdi.
        set_band: Function {
            rva: 0x4DA_C230,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57],
            rip_relative: &[],
        },
        slots: 0x9C3_E108,
        classes: 0x9C3_E1D0,
        limits: 0x9C3_E1C0,
        starved: 0x98D_26D0,
        pressure: 0x98C_C2A6,
        reserve: 0x98C_C298,
        used: 0x98D_26D8,
        budget: 0x9C3_E060,
        step: 0xAB5_D020,
        view: 0x712_8818,
        scales: 0x712_8834,
        mip_bias: 0x75B_3120,
        motion: 0x98D_7800,
    }),
    video_planes: Some(VideoPlanes {
        // push rsi, rdi, rbx; sub rsp, 20h.
        writeback: Function {
            rva: 0x532_F140,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        no_textures_at: 408,
        state_at: 452,
        playing: 9,
        set_at: 108,
        sets_at: 112,
        set_stride: 80,
        plane_stride: 16,
        sets: 3,
        planes: 5,
    }),
    heap_events: Some(HeapEvents {
        // lea rax, [rdx+rcx-1].
        writeback: Function {
            rva: 0x4E4_B670,
            entry: &[0x48, 0x8D, 0x44, 0x0A, 0xFF],
            rip_relative: &[],
        },
        // movzx eax, byte [rip+...] (a buffer index), RIP-relative.
        flip: Function {
            rva: 0x267_84B0,
            entry: &[0x0F, 0xB6, 0x05, 0x4D, 0x5E, 0x13, 0x05],
            rip_relative: &[3],
        },
        // push r15, r14, r13.
        enqueue_lists: Function {
            rva: 0x2A_42D0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        enqueue_batch: Function {
            rva: 0x60_7530,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        discard_batch: Function {
            rva: 0x1F_6130,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, rsi.
        kick: Function {
            rva: 0x5_7300,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        // push r15, r14, rsi.
        kick_async: Function {
            rva: 0x9_4460,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        // push rsi, rbx; sub rsp, 28h.
        end_phase_submit: Function {
            rva: 0x6_0780,
            entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        material_create: Function {
            rva: 0x4F9_66A0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        material_set_param: Function {
            rva: 0x4F9_6890,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, r12.
        material_copy_param: Function {
            rva: 0x128_08C0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
            rip_relative: &[],
        },
        // push r15, r14, r12.
        material_set_texture: Function {
            rva: 0x4F6_69B0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
            rip_relative: &[],
        },
        // push rbp, r15, r14.
        material_rebuild_textures: Function {
            rva: 0x249_A790,
            entry: &[0x55, 0x41, 0x57, 0x41, 0x56],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        material_bind: Function {
            rva: 0x4DA_8BD0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        hit_record: Function {
            rva: 0x4EE_0570,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        hit_table_at: 64,
        // push r14, rsi, rdi, rbx.
        record_rebuild: Function {
            rva: 0x4F3_F640,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        drawpacket_build: Function {
            rva: 0x35A_3B80,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        view_finish: Function {
            rva: 0x3_1890,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        view_items: ViewItems {
            view_at: 0x184,
            lists: 0x856_3F08,
            list_stride: 16,
            count_at: 4,
            entries_at: 8,
            entry: 24,
            entry_entity_at: 8,
            skip_at: 0x33C,
            skip_bit: 4,
            item_count_at: 0x2B0,
            items_at: 0x160,
            items_most: 23,
            item_key_at: 0xA0,
            view_shift: 25,
            sub_shift: 23,
            sub_mask: 3,
            lod_lists_at: 0x28,
            lods: 4,
            list_entry: 4,
            record_count_at: 32,
            map: 0x876_FC48,
            map_group: 0x90,
            entry_object_at: 0,
            pool_at: 0x30,
            pools: 0xABB_E7C0,
            pool_stride_at: 8,
            pool_generations_at: 0x28,
        },
        frame_heaps: FrameHeapGlobals {
            base: 0x77A_E310,
            state: 0x77A_E340,
            buffers: 0x77A_E1D0,
            buffer_stride: 0x18,
            buffer_slots: 3,
            sizes: 0x77A_E260,
            counts: 0x77A_E280,
            written_back: [1, 2, 3],
            cards: [4],
            gpupool: 0x77A_E390,
            gpupool_size: 0x77A_E398,
        },
        transient: TransientPages {
            pool_base: 0x75D_F1B8,
            pool_size: 0x75D_F1D0,
            page_count: 0x75D_F1C8,
            page_size: 0x75D_F1CC,
            batch_entries_at: 0x58,
            entry_next_at: 0x70,
            entry_freed_at: 0x68,
            page_next_at: 0x38,
            page_memory_at: 0x10,
            entry_taken_at: 0x60,
            page_next_taken_at: 0x30,
            page_at: 0x88,
            cursor_at: 0x90,
            left_at: 0x98,
            trim: 0x80,
            context_cmdbuf_at: 0x1_2780,
            submit_flag_at: 0xC,
            submit_flag: 1,
        },
        materials: MaterialInstances {
            handles_at: 0x30,
            handle: 16,
            stamp_at: 8,
            block_count_at: 0,
            block_sizes_at: 24,
            params_at: 80,
            param_stride: 16,
            param_block_at: 8,
            param_kind_at: 12,
            param_constant: 3,
            table_slots_at: 3325,
            table_slot: 4,
            view_index_base: 0xA94_3AA8,
            bind_root_at: 0,
            bind_view_at: 1,
            bind_textures_at: 2,
            no_root_constant: 0xFF,
        },
        record_pool: RecordPool {
            rebuild_at: 16,
            index_mask: 0x3F_FFFF,
            pool: 0x8F2_37C8,
            records_at: 16,
            stride_at: 32,
            record: 48,
        },
        draw_record_at: 0x60,
        draw_record: 92,
    }),
    rain_height_range: Some(RainHeightRange {
        // push rsi, rdi; sub rsp, 38h.
        prepare: Function {
            rva: 0x200_E050,
            entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38],
            rip_relative: &[],
        },
        reads: [
            CallSite {
                rva: 0x359_DEFD,
                bytes: [0xE8, 0x2E, 0xB5, 0xC0, 0xFD],
            },
            CallSite {
                rva: 0x359_DF10,
                bytes: [0xE8, 0x1B, 0xB5, 0xC0, 0xFD],
            },
        ],
        range_at: 0xF50,
    }),
    speech: Some(Speech {
        // push r15, r14, r13 / push r15, r14, r12 / push r14, rsi, rdi, rbp, rbx.
        line_play: Function {
            rva: 0x1AA_9BB0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        prepare_sound: Function {
            rva: 0x2A9_B810,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
            rip_relative: &[],
        },
        prepare_with_dsp: Function {
            rva: 0x2A9_C100,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
    }),
    audio_mix_unlock: Some(AudioMixUnlock {
        // je title+0x526_7CFB (the epilogue and ret that skip the unlock).
        rva: 0x526_7747,
        bytes: [0x0F, 0x84, 0xAE, 0x05, 0x00, 0x00],
        // mov rcx, rdi; add rsp, 468h; pop rbx, rbp, rdi, rsi, r12, r13,
        // r14, r15; vzeroupper; jmp title+0x4D9_DAB0 (the unlock).
        tail: 0x526_7C7F,
        tail_bytes: [
            0x48, 0x89, 0xF9, 0x48, 0x81, 0xC4, 0x68, 0x04, 0x00, 0x00, 0x5B, 0x5D, 0x5F, 0x5E,
            0x41, 0x5C, 0x41, 0x5D, 0x41, 0x5E, 0x41, 0x5F, 0xC5, 0xF8, 0x77, 0xE9, 0x13, 0x5E,
            0xB3, 0xFF,
        ],
        // push rsi, rdi, rbx; sub rsp, 20h.
        no_output: Function {
            rva: 0x5A6_5430,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
    }),
    first_person: Some(FirstPerson {
        // push r15, r14, rsi, rdi, rbx.
        select: Function {
            rva: 0x83_17A0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        view_state: 0x507_3C20,
        view_mode_at: 0x98,
    }),
    // ja +326h becomes nops (fast mouse turns keep full motion vectors).
    turn_limit: Some(Load {
        rva: 0x87_52D4,
        old: &[0x0F, 0x87, 0x26, 0x03, 0, 0],
        new: &[0x90; 6],
    }),
    dyn_compaction: Some(Load {
        rva: 0xCC_552C,
        old: &[
            0x66, 0x89, 0x05, 0xD5, 0x85, 0x74, 0x07, 0x88, 0x1D, 0x77, 0x83, 0x74, 0x07, 0x88,
            0x1D, 0x72, 0x83, 0x74, 0x07, 0xE8, 0x2C, 0x8A, 0x91, 0x00,
        ],
        new: &[
            0x66, 0x89, 0x05, 0xD5, 0x85, 0x74, 0x07, 0x88, 0x1D, 0x77, 0x83, 0x74, 0x07, 0x66,
            0x0F, 0x1F, 0x44, 0x00, 0x00, 0xE8, 0x2C, 0x8A, 0x91, 0x00,
        ],
    }),
    tlas_audit: Some(TlasAudit {
        site: 0x16E_FB58,
        create: 0x4EE_1860,
        scenes: 0x840_A500,
        scene_count: 0x840_A4F4,
        scene_stride: 0x460,
        scene_partitions: 0x68,
    }),
    letterbox: Some(Letterbox {
        // `vmovsd xmm2, [rip + 0x7facd92]` (0x1914932).
        before: (
            0x191_4932,
            &[0xc5, 0xfb, 0x10, 0x15, 0x92, 0xcd, 0xfa, 0x07],
        ),
        // `vmulps xmm0, xmm2, xmm0` -> `vxorps xmm0, xmm2, xmm2` (0x1914942).
        patch: Load {
            rva: 0x191_4942,
            old: &[0xc5, 0xe8, 0x59, 0xc0],
            new: &[0xc5, 0xe8, 0x57, 0xc2],
        },
        // `vmovlps [rip + 0x7facd8a], xmm0` (0x1914946).
        after: (
            0x191_4946,
            &[0xc5, 0xf8, 0x13, 0x05, 0x8a, 0xcd, 0xfa, 0x07],
        ),
    }),
    aim_vignette: Some(AimVignette {
        guards: [
            // cmp byte [rip+7700FF6h], 1; jne +27h: SPOTMETER_aiming block.
            (
                0x49_6aaf,
                &[0x80, 0x3d, 0xf6, 0x0f, 0x70, 0x07, 0x01, 0x75, 0x27],
            ),
            // test al, 40h; sete cl; or cl, bl; test cl, 1; jne +43h: SPOTMETER_fast block.
            (
                0x49_6b47,
                &[
                    0xa8, 0x40, 0x0f, 0x94, 0xc1, 0x08, 0xd9, 0xf6, 0xc1, 0x01, 0x75, 0x43,
                ],
            ),
        ],
    }),
    weather: Some(Weather {
        // `mov r8b, 1` -> `mov r8b, bl` inside SET_WEATHER_TYPE (honors bPersist=0 on overtime transitions).
        overtime_persist_patch: Load {
            rva: 0x3E9_5141,
            old: &[0x41, 0xB0, 0x01],
            new: &[0x41, 0x88, 0xD8],
        },
        // mov ecx, [rip + 0x06C8DCB6] (m_forceTypeIndex).
        clear_weather_persist: Function {
            rva: 0x3EB_8510,
            entry: &[0x8B, 0x0D, 0xB6, 0xDC, 0xC8, 0x06],
            rip_relative: &[2],
        },
        // push rsi; sub rsp, 20h.
        reset_weather_overrides: Function {
            rva: 0x3E8_FC40,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        // push r15, r14, r13.
        find_weather_in_season: Function {
            rva: 0x237_0A60,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        // push rsi, rdi, rbx; sub rsp, 40h.
        handoff_to_dynamic: Function {
            rva: 0x237_0C10,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40],
            rip_relative: &[],
        },
        // sub rsp, 38h; mov r8, rdx.
        eval_offset_hours: Function {
            rva: 0x237_0E40,
            entry: &[0x48, 0x83, 0xEC, 0x38, 0x49, 0x89, 0xD0],
            rip_relative: &[],
        },
        // mov edx, [rcx]; mov rax, [rip + 0x087D562F] (m_weatherSetsPtr).
        get_prev_day_pattern: Function {
            rva: 0x237_0F00,
            entry: &[0x8B, 0x11, 0x48, 0x8B, 0x05, 0x2F, 0x56, 0x7D, 0x08],
            rip_relative: &[5],
        },
        // push rsi; sub rsp, 50h.
        update_dynamic: Function {
            rva: 0x237_0F50,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x50],
            rip_relative: &[],
        },
        // push r14, rsi, rdi, rbx.
        update_overtime: Function {
            rva: 0x237_1B40,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        // push rsi, rdi; sub rsp, 28h.
        weather_clock_save: Function {
            rva: 0x288_0CB0,
            entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28],
            rip_relative: &[],
        },
        // push rsi; sub rsp, 20h.
        weather_clock_load: Function {
            rva: 0x288_0D50,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        calls: WeatherCalls {
            lock_mutex: 0x000_4B40,
            unlock_mutex: 0x4D9_DAB0,
            condition_is_active: 0x00F_CE80,
            get_ms_per_game_min: 0x036_39B0,
            eval_dynamic_at_date: 0x158_12E0,
            set_weather_cycle_season: 0x237_0890,
            clear_forced_weather: 0x237_0E70,
            start_overtime_weather: 0x237_0EB0,
            find_segment_end_time: 0x237_1ED0,
            find_segment_start_time: 0x237_1F30,
            get_time_scale_for_tod: 0x434_5340,
            frac_day_to_hms: 0x4EB_B950,
            diff_seconds: 0x51A_CF50,
            add_seconds: 0x51A_CFB0,
            add_days: 0x51A_D0A0,
            epoch_seconds: 0x535_1DC0,
            days_since_year: 0x535_1DF0,
        },
        globals: WeatherGlobals {
            story_cond_slots: 0x9DF_7A28,
            story_cond_table_ptr: 0x9DF_7A30,
            script_mutex: 0xAAD_44E0,
            weather_mutex: 0xAB4_5E60,
            atmos_preset_mgr_ptr: 0x856_E340,
            on_mission_flag: 0x9E4_0E38,
            clock_paused_flag: 0x7F0_28B3,
            clock: 0xAB5_CDC0,
            frame_dt: 0xABB_EF4C,
            clock_time_scale: 0xAB4_9E78,
            day_offset: 0xAB4_6140,
            time_offset: 0xAB4_6144,
            over_type_idx: 0xAB4_61B0,
            over_dur_ms: 0xAB4_61B4,
            over_rem_ms: 0xAB4_61B8,
            release_dur: 0xAB4_61C0,
            persist_after_over: 0xAB4_61C5,
            release_pending: 0xAB4_61C6,
            hold_until_epoch_sec: 0xAB4_61C8,
            force_type_idx: 0xAB4_61CC,
            freeze_weather: 0xAB4_61D0,
            script_trans_prev: 0xAB4_61E8,
            script_trans_next: 0xAB4_61EC,
            override_type_idx: 0xAB4_6418,
            transition_frac: 0xAB4_651C,
            day_patterns_ptr: 0xAB4_6528,
            day_patterns_count: 0xAB4_6530,
            weather_sets_ptr: 0xAB4_6538,
            weather_set_count: 0xAB4_6540,
            active_cycle_idx: 0xAB4_6548,
            active_season_idx: 0xAB4_654C,
        },
        story_stages: [
            (0x9817_5B29, 3, 0),
            (0x47B0_3A5C, 2, 0),
            (0x35C1_167E, 1, 1),
            (0x63F7_F2EB, 1, 0),
            (0x0161_2DBB, 0, 1),
        ],
    }),
    record_pools: Some(RecordPools {
        // `push r15, r14, rsi, rdi, rbx; sub rsp, 40h` (0x5C5FF00).
        gpu_slabs_init: Function {
            rva: 0x5C5_FF00,
            entry: &[
                0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40,
            ],
            rip_relative: &[],
        },
        r3_slab_size: 0xA94_3918,
        r4_slab_size: 0xA94_3920,
        // `push r15, r14, r13, r12, rsi, rdi, rbp, rbx` (0x0CC8170).
        frameheap_layout_init: Function {
            rva: 0x0CC_8170,
            entry: &[
                0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
            ],
            rip_relative: &[],
        },
        record48_count_offset: 0x18,
        // `mov rax, [rip + 0x5AEFFD9]` (`g_gameconfig_pools`, 0x50CEF10).
        gpupool_count_lookup: Function {
            rva: 0x50C_EF10,
            entry: &[0x48, 0x8B, 0x05, 0xD9, 0xFF, 0xAE, 0x05],
            rip_relative: &[3],
        },
        record32_pool_index: 9,
    }),
    pool_full: Some(PoolFull {
        take: Function {
            rva: 0xC3_2580,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        trap: Load {
            rva: 0xC3_263B,
            old: &[0x31, 0xFF, 0xE9, 0xA6, 0x00, 0x00, 0x00, 0xCC, 0x31, 0xFF],
            new: &[0x31, 0xFF, 0xE9, 0xA6, 0x00, 0x00, 0x00, 0xEB, 0xF7, 0xCC],
        },
        pool: 0xA9E_C960,
        storage_at: 0x0,
        count_at: 0xC,
        in_use_at: 0x10,
        head_at: 0x20,
        empty: 0x1_FFFE,
    }),
    job_pool: Some(JobPool {
        // `call sub_1450CEF40` at title+0x5ADA160 in `sub_145ADA140`.
        size_lookup: CallSite {
            rva: 0x5AD_A160,
            bytes: [0xE8, 0xDB, 0x4D, 0x5F, 0xFF],
        },
        lookup: 0x50C_EF40,
        hash: 0x2B86_8553,
        default: 1,
        pool: 0x99A_AD38,
        element_size_at: 0x8,
        count_at: 0xC,
        in_use_at: 0x10,
        element_size: 0x9660,
    }),
    veh_free_list: Some(VehFreeList {
        first_fit: Function {
            rva: 0x262_6830,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        last_fit: Function {
            rva: 0x262_6930,
            entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        free: Function {
            rva: 0xAD_5100,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        count: 0x908_F01C,
        table: 0x908_F020,
        first_free: 0x908_F02E,
        head: 0x908_F030,
        sentinel: 0x908_F032,
        header: 0x908_F018,
        header_len: 0x30,
        records: 0x908_EFF0,
        record_count: 0x908_F040,
    }),
    spin_fixes: Some(SpinFixes {
        // push r15, r14, rsi, rdi, rbp, rbx; sub rsp, 28h.
        critical_lock: Function {
            rva: 0x4B40,
            entry: &[
                0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28,
            ],
            rip_relative: &[],
        },
        critical_slow_wait: 0xA7_C330,
        get_current_tid: 0x10D_65A0,
        tls_tid_at: 0x1454,
        // mov eax, [rcx+4]; mov r8d, eax; mov edx, eax.
        mpmc_pop: Function {
            rva: 0x4D9_DA60,
            entry: &[0x8B, 0x41, 0x04, 0x41, 0x89, 0xC0, 0x89, 0xC2],
            rip_relative: &[],
        },
        // push r15..rbx; sub rsp, 38h.
        frameheap_alloc: Function {
            rva: 0x3_1E30,
            entry: &[
                0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83,
                0xEC, 0x38,
            ],
            rip_relative: &[],
        },
        frameheap_align_table: 0x620_85C0,
        frameheap_bias: 0x77A_E2A0,
        frameheap_base: 0x77A_E310,
        frameheap_buffers: 0x77A_E1D0,
        frameheap_buffer_stride: 0x18,
        frameheap_state: 0x77A_E340,
    }),
    frame_ring: Some(FrameRing {
        // push r15, r14, r13, r12, rsi, rdi, rbp, rbx (0x2478440).
        graphics_init: Function {
            rva: 0x247_8440,
            entry: &[
                0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
            ],
            rip_relative: &[],
        },
        // 0x2478465: call 0x145caba60; mov eax, dword ptr [rip + 0x84cb4a0] (0xA943910).
        anchor_rva: 0x247_8465,
        anchor_bytes: &[
            0xE8, 0xF6, 0x35, 0x83, 0x03, 0x8B, 0x05, 0xA0, 0xB4, 0x4C, 0x08,
        ],
        page_size: 0xA94_3910,
        page_count: 0xA94_3914,
    }),
}];

/// Cutscene letterbox bar removal (`apps/velo` `letterbox.rs`, ported from
/// upstream patch): replaces `vmulps xmm0, xmm2, xmm0` with
/// `vxorps xmm0, xmm2, xmm2` to zero the letterbox bar height after verifying
/// the surrounding `vmovsd` and `vmovlps` instructions.
#[derive(Debug, Clone, Copy)]
pub struct Letterbox {
    pub before: (usize, &'static [u8]),
    pub patch: Load,
    pub after: (usize, &'static [u8]),
}

/// Darker edge vignette when aiming or moving fast (`apps/velo` `hooks::aim_vignette`,
/// `VELO_AIM_VIGNETTE=0`, or automatically when `VELO_VIGNETTE=0` unless `VELO_AIM_VIGNETTE=1`).
///
/// `title+0x49_6970` applies exposure spotmeter modifiers based on camera state:
/// `SPOTMETER_aiming` when aiming and `SPOTMETER_fast` when moving fast. When disabled,
/// both blocks are skipped by rewriting the trailing `jne rel8` (`75 xx`) of each guard
/// to `jmp rel8` (`EB xx`) with the same forward displacement.
///
/// Community spotmeter vignette patch (GPL-3.0-or-later), rebased onto this build table.
#[derive(Debug, Clone, Copy)]
pub struct AimVignette {
    /// Image offsets and expected guard bytes for the aiming and high-speed blocks, each
    /// ending in the short `jne rel8` (`75 xx`) that skips its block.
    pub guards: [(usize, &'static [u8]); 2],
}

impl AimVignette {
    /// Image offsets of the two guards' trailing `jne rel8` instructions.
    pub const fn jumps(&self) -> [usize; 2] {
        let [(aim, a), (fast, f)] = self.guards;
        [aim + a.len() - 2, fast + f.len() - 2]
    }
}

/// Dynamic weather progression and seasonal schedule fixes (`apps/velo`
/// `weather.rs`). Upstream community weather fix (GPL-3.0-or-later)
/// (maxdoorman, GPL-3.0-or-later).
#[derive(Debug, Clone, Copy)]
pub struct Weather {
    pub overtime_persist_patch: Load,
    pub clear_weather_persist: Function,
    pub reset_weather_overrides: Function,
    pub find_weather_in_season: Function,
    pub handoff_to_dynamic: Function,
    pub eval_offset_hours: Function,
    pub get_prev_day_pattern: Function,
    pub update_dynamic: Function,
    pub update_overtime: Function,
    pub weather_clock_save: Function,
    pub weather_clock_load: Function,
    pub calls: WeatherCalls,
    pub globals: WeatherGlobals,
    pub story_stages: [(u32, u32, u32); 5],
}

/// Title functions called by `apps/velo/src/weather.rs`, by offset in the image.
#[derive(Debug, Clone, Copy)]
pub struct WeatherCalls {
    pub lock_mutex: usize,
    pub unlock_mutex: usize,
    pub condition_is_active: usize,
    pub get_ms_per_game_min: usize,
    pub eval_dynamic_at_date: usize,
    pub set_weather_cycle_season: usize,
    pub clear_forced_weather: usize,
    pub start_overtime_weather: usize,
    pub find_segment_end_time: usize,
    pub find_segment_start_time: usize,
    pub get_time_scale_for_tod: usize,
    pub frac_day_to_hms: usize,
    pub diff_seconds: usize,
    pub add_seconds: usize,
    pub add_days: usize,
    pub epoch_seconds: usize,
    pub days_since_year: usize,
}

/// Title globals read or updated by `apps/velo/src/weather.rs`, by offset in the image.
#[derive(Debug, Clone, Copy)]
pub struct WeatherGlobals {
    pub story_cond_slots: usize,
    pub story_cond_table_ptr: usize,
    pub script_mutex: usize,
    pub weather_mutex: usize,
    pub atmos_preset_mgr_ptr: usize,
    pub on_mission_flag: usize,
    pub clock_paused_flag: usize,
    pub clock: usize,
    pub frame_dt: usize,
    pub clock_time_scale: usize,
    pub day_offset: usize,
    pub time_offset: usize,
    pub over_type_idx: usize,
    pub over_dur_ms: usize,
    pub over_rem_ms: usize,
    pub release_dur: usize,
    pub persist_after_over: usize,
    pub release_pending: usize,
    pub hold_until_epoch_sec: usize,
    pub force_type_idx: usize,
    pub freeze_weather: usize,
    pub script_trans_prev: usize,
    pub script_trans_next: usize,
    pub override_type_idx: usize,
    pub transition_frac: usize,
    pub day_patterns_ptr: usize,
    pub day_patterns_count: usize,
    pub weather_sets_ptr: usize,
    pub weather_set_count: usize,
    pub active_cycle_idx: usize,
    pub active_season_idx: usize,
}

/// Boot-time expansion of the 48-byte render record pool (`g_heap_events_pool`,
/// backed by GPU slab R3) and the 32-byte GPU record pool (`pool[9]`, hash
/// `0x037D22C8`, backed by GPU slab R4) to prevent `0xC0000005` write `+0x10`
/// exhaustion crashes at `title+0x4F3FC13` (`apps/velo` `poolfix.rs`).
#[derive(Debug, Clone, Copy)]
pub struct RecordPools {
    /// `FUN_145c5ff00() -> u64`: allocates GPU slabs R3 and R4 from the u64 byte
    /// sizes stored at `r3_slab_size` and `r4_slab_size`.
    pub gpu_slabs_init: Function,
    pub r3_slab_size: usize,
    pub r4_slab_size: usize,
    /// `FUN_140cc8170(cfg, r4_bytes, param_3)`: slices R3/R4; reads the 48-byte
    /// render record pool count `u32` at `cfg + record48_count_offset`.
    pub frameheap_layout_init: Function,
    pub record48_count_offset: usize,
    /// `FUN_1450cef10(pool_idx: u32) -> u32`: returns the configured entry count
    /// for each of the 24 GPU sub-pools (used by R4 sizing, `atMemoryPool` setup,
    /// and graphics/compute SRV binding).
    pub gpupool_count_lookup: Function,
    /// Index of the 32-byte GPU record pool in `DAT_146500890[0..24]` (stride 32).
    pub record32_pool_index: u32,
}

/// A title pool whose take traps (`int3`) when its free list is empty or
/// its storage was never made (`apps/velo` `poolfull.rs`). The take's other
/// empty return is already checked by every caller, so the trap is turned
/// into a jump to it, and the take is detoured to count the empty returns
/// that met a full or unbacked pool.
#[derive(Debug, Clone, Copy)]
pub struct PoolFull {
    /// `take(kind, source, key, flag, extra) -> element or 0`.
    pub take: Function,
    /// The take's empty return (`xor edi, edi; jmp` to the epilogue), then
    /// the trap both pool checks branch to and the `xor edi, edi` after it:
    /// `new` makes the trap a short jump back to the empty return.
    pub trap: Load,
    /// The title's global that points at the pool, and in the pool its
    /// storage pointer, element count, elements in use and free-list head.
    pub pool: usize,
    pub storage_at: usize,
    pub count_at: usize,
    pub in_use_at: usize,
    pub head_at: usize,
    /// The free-list head's low 32 bits when no element is free.
    pub empty: u32,
}

/// The frame task graph's pool of parallel-for batch contexts (`apps/velo` `jobpool.rs`):
/// scaled at boot so heavy frames do not run out of batch contexts and hit `int3` at title+0x8F67E7.
#[derive(Debug, Clone, Copy)]
pub struct JobPool {
    pub size_lookup: CallSite,
    pub lookup: usize,
    pub hash: u32,
    pub default: u32,
    pub pool: usize,
    pub element_size_at: usize,
    pub count_at: usize,
    pub in_use_at: usize,
    pub element_size: u32,
}

/// The vehicles' GPU buffer pool's free list, its walks guarded against loops (`apps/velo` `vehfree.rs`).
#[derive(Debug, Clone, Copy)]
pub struct VehFreeList {
    pub first_fit: Function,
    pub last_fit: Function,
    pub free: Function,
    pub count: usize,
    pub table: usize,
    pub first_free: usize,
    pub head: usize,
    pub sentinel: usize,
    pub header: usize,
    pub header_len: usize,
    pub records: usize,
    pub record_count: usize,
}

/// The title's first-person view, which no control of its reaches
/// (`velo_hle::firstperson`). Seen working in this build on foot and in a
/// car (2026-12-04, under another layer, from the same hook). What did not
/// work there: asking for the camera's hash at the camera switch
/// (title+0x1DBBD50) or holding the director's phone flags (+0xBEB to
/// +0xBEE) leaves the camera at the hips; the class
/// `camFirstPersonOrFreeCam` (factory title+0x3236360) ships no metadata.
///
/// Its field of view stays the title's (issue #490): the hook holds a view
/// mode and reaches nothing of the camera picked. The one field of view
/// the layer knows is the drawn frame's in [`Viewports`] (`perspective`),
/// a copy the title has made by then: nothing is known to make a
/// projection from it, and a value there other than the upscaler
/// dispatch's has frame generation leave the frame out
/// (`velo_gpu::dlssfg` `View::of`). Not found yet: where the picked camera,
/// or its metadata, holds the field of view its frame is made from, on the
/// camera thread; and whether on foot and at the wheel it is the same
/// field (`velo_hle::vehicle` `seat` tells the two apart, while one of its
/// own options is on). Written there, the record and the dispatch follow
/// by the title's own path.
#[derive(Debug, Clone, Copy)]
pub struct FirstPerson {
    /// The camera selector, on the title's camera thread: it picks the
    /// first-person camera (metadata hash 0xE7F48565, the one the phone
    /// uses in a car) when the title's own test (title+0xB79480) finds the
    /// view mode 2. Its arguments are not known: the hook keeps every
    /// register.
    pub select: Function,
    /// Offset in the image of the accessor (no arguments) of the object
    /// that holds the view mode, a u32 at `view_mode_at` in it.
    pub view_state: usize,
    pub view_mode_at: usize,
}

/// The hooks of the build with this BLAKE3 hash, if we have any for it.
pub fn hooks(blake3_hex: &str) -> Option<&'static Hooks> {
    HOOKS
        .iter()
        .find(|hook| hook.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The early return's `je` is retargeted from the plain epilogue to the
    /// unlocking exit, and nothing else about the instruction changes.
    #[test]
    fn the_audio_mix_early_return_goes_to_the_unlocking_exit() {
        for hook in HOOKS {
            let Some(this_audio_mix_unlock) = hook.audio_mix_unlock else {
                continue;
            };
            let following = this_audio_mix_unlock.rva as i64 + 6;
            let previous =
                i32::from_le_bytes(this_audio_mix_unlock.bytes[2..].try_into().unwrap()) as i64;
            assert_eq!(this_audio_mix_unlock.bytes[..2], [0x0F, 0x84], "a je rel32");
            assert!(
                following + previous > this_audio_mix_unlock.tail as i64,
                "the plain epilogue follows the unlocking exit"
            );
            let updated = this_audio_mix_unlock.patched().expect("in reach");
            assert_eq!(updated[..2], [0x0F, 0x84]);
            let relative = i32::from_le_bytes(updated[2..].try_into().unwrap()) as i64;
            assert_eq!(following + relative, this_audio_mix_unlock.tail as i64);
        }
        let and_then_result =
            hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
                .and_then(|value| value.audio_mix_unlock)
                .expect("the build's entry");
        assert_eq!(
            and_then_result.patched(),
            Some([0x0F, 0x84, 0x32, 0x05, 0x00, 0x00])
        );
    }

    /// The turn limit is one `ja rel32` made nops of the same length: the way
    /// of a slow turn, with nothing else in the function moved.
    #[test]
    fn the_turn_limit_is_a_ja_made_nops_of_its_length() {
        for hook in HOOKS {
            let Some(this_turn_limit) = hook.turn_limit else {
                continue;
            };
            assert_eq!(this_turn_limit.old.len(), this_turn_limit.new.len());
            assert_eq!(this_turn_limit.old[..2], [0x0F, 0x87], "a ja rel32");
            assert!(this_turn_limit.new.iter().all(|&this_new| this_new == 0x90));
        }
        let and_then_result =
            hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
                .and_then(|value| value.turn_limit)
                .expect("1.0.2.1 turn_limit entry");
        assert_eq!(and_then_result.rva, 0x87_52D4);
        assert_eq!(and_then_result.old, [0x0F, 0x87, 0x26, 0x03, 0x00, 0x00]);
    }

    #[test]
    fn the_dyn_compaction_gut_nops_only_the_dynamic_flag_store() {
        let and_then_result =
            hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
                .and_then(|value| value.dyn_compaction)
                .expect("1.0.2.1 dyn_compaction entry");
        let store_target = |location: usize| {
            assert_eq!(
                and_then_result.old[location..location + 2],
                [0x88, 0x1D],
                "mov byte [rip+disp32], bl at {location}"
            );
            let disp = i32::from_le_bytes(
                and_then_result.old[location + 2..location + 6]
                    .try_into()
                    .unwrap(),
            );
            (and_then_result.rva + location + 6).wrapping_add_signed(disp as isize)
        };
        assert_eq!(and_then_result.rva, 0xCC_552C);
        assert_eq!(and_then_result.old.len(), and_then_result.new.len());
        assert_eq!(store_target(7), 0x840_D8B0, "the static flag's store, kept");
        assert_eq!(
            store_target(13),
            0x840_D8B1,
            "the dynamic flag's store, gutted"
        );
        let modified: Vec<usize> = (0..and_then_result.old.len())
            .filter(|&index| and_then_result.old[index] != and_then_result.new[index])
            .collect();
        assert_eq!(modified.first(), Some(&13));
        assert!(
            modified
                .iter()
                .all(|this_modified| (13..19).contains(this_modified))
        );
        assert_eq!(
            and_then_result.new[13..19],
            [0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
            "a 6-byte nop"
        );
        assert_eq!(
            and_then_result.old[19], 0xE8,
            "the call after the stores is kept whole"
        );
    }

    /// The trap becomes `jmp short` back to the take's own empty return,
    /// whose bytes are kept, and nothing after the trap changes length.
    #[test]
    fn the_pool_trap_jumps_back_to_the_empty_return() {
        let and_then_result =
            hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
                .and_then(|value| value.pool_full)
                .expect("1.0.2.1 pool_full entry");
        let (previous, updated) = (and_then_result.trap.old, and_then_result.trap.new);
        assert_eq!(previous.len(), updated.len());
        assert_eq!(previous[..7], updated[..7], "the empty return is kept");
        assert_eq!(previous[..3], [0x31, 0xFF, 0xE9], "xor edi, edi; jmp rel32");
        assert_eq!(previous[7], 0xCC, "the trap");
        assert_eq!(updated[7], 0xEB, "jmp rel8");
        let after_jump = and_then_result.trap.rva as i64 + 9;
        assert_eq!(
            after_jump + i64::from(updated[8] as i8),
            and_then_result.trap.rva as i64
        );
        assert_eq!(
            and_then_result.take.rva + 0xBB,
            and_then_result.trap.rva,
            "the trap window sits inside the take"
        );
        assert!(
            and_then_result.take.entry.len() >= 5 && and_then_result.take.rip_relative.is_empty()
        );
        assert_eq!(and_then_result.empty, 0x1_FFFE);
    }

    #[test]
    fn weather_record_pools_and_letterbox_entries_are_well_formed() {
        let hooks_result =
            hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
                .expect("1.0.2.1 hook table");

        // #110: weather engine mutex is distinct from script mutex.
        let w = hooks_result.weather.expect("weather entry");
        assert_eq!(w.globals.script_mutex, 0xAAD_44E0);
        assert_eq!(w.globals.weather_mutex, 0xAB4_5E60);

        // #105: record pools prologues and RIP-relative displacement bounds.
        let rp = hooks_result.record_pools.expect("record_pools entry");
        assert!(rp.gpu_slabs_init.entry.len() >= 5);
        assert!(rp.frameheap_layout_init.entry.len() >= 5);
        assert!(rp.gpupool_count_lookup.entry.len() >= 5);
        assert_eq!(rp.record48_count_offset, 0x18);
        assert_eq!(rp.record32_pool_index, 9);
        for &off in rp.gpupool_count_lookup.rip_relative {
            assert!(off + 4 <= rp.gpupool_count_lookup.entry.len());
        }

        // #65: letterbox patch is an in-place 4-byte VEX vmulps -> vxorps rewrite.
        let lb = hooks_result.letterbox.expect("letterbox entry");
        assert_eq!(lb.patch.old.len(), lb.patch.new.len());
        assert_eq!(lb.patch.old.len(), 4);
        assert!(lb.before.0 + lb.before.1.len() <= lb.patch.rva);
        assert_eq!(lb.patch.rva + lb.patch.old.len(), lb.after.0);
    }

    #[test]
    fn frame_ring_entry_matches_graphics_init_and_page_size_load() {
        let fr = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|value| value.frame_ring)
            .expect("1.0.2.1 frame_ring entry");
        assert_eq!(fr.graphics_init.rva, 0x247_8440);
        assert!(fr.graphics_init.entry.len() >= 5);
        assert!(fr.graphics_init.rip_relative.is_empty());
        assert_eq!(fr.anchor_rva, 0x247_8465);
        assert_eq!(fr.anchor_bytes.len(), 11);
        assert_eq!(fr.anchor_bytes[0], 0xE8, "call rel32");
        assert_eq!(
            &fr.anchor_bytes[5..7],
            &[0x8B, 0x05],
            "mov eax, [rip + rel32]"
        );
        let disp = i32::from_le_bytes(fr.anchor_bytes[7..11].try_into().unwrap()) as i64;
        let target = fr.anchor_rva as i64 + fr.anchor_bytes.len() as i64 + disp;
        assert_eq!(target as usize, fr.page_size);
        assert_eq!(fr.page_size, 0xA94_3910);
        assert_eq!(fr.page_count, fr.page_size + 4);
    }

    #[test]
    fn the_aim_vignette_guards_end_in_a_short_jne() {
        let av = hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
            .and_then(|value| value.aim_vignette.as_ref())
            .expect("1.0.2.1 aim_vignette table");
        assert_eq!(av.guards[0].0, 0x49_6aaf);
        assert_eq!(av.guards[1].0, 0x49_6b47);
        assert_eq!(av.jumps(), [0x49_6ab6, 0x49_6b51]);
        for (_, raw_bytes) in av.guards {
            assert_eq!(
                raw_bytes[raw_bytes.len() - 2],
                0x75,
                "guard must end in jne rel8"
            );
        }
    }
}
