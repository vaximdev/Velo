//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

#[cfg(feature = "aftermath")]
mod aftermath;
mod allocators;
mod askwhy;
mod barriers;
mod bufahead;
mod bufobj;
pub mod bvh;
mod byteviews;
pub mod capture;
mod card_pool;
pub mod cardmem;
pub mod console;
#[cfg(feature = "diagnostics")]
mod constcheck;
pub mod copyback;
mod copyslab;
#[cfg(feature = "diagnostics")]
mod copystat;
mod directslab;
pub mod dlss;
pub mod dlssfg;
/// The programs of the title's depth of field, listed; nothing acts on them yet.
pub mod dof;
mod drivercache;
pub mod ffx;
pub mod framewaits;
pub mod framewarp;
pub mod fsr;
mod fsrfg;
mod gbuffer;
pub mod gut_uma;
pub(crate) mod heapahead;
pub mod heapfeed;
mod heaps;
mod hostmem;
pub mod hot_swap;
pub mod inplace;
mod keptagain;
mod made;
pub mod mfg;
/// Streamed mip levels on the card, under handles (in the title's memory's place).
pub mod mips;
pub mod mv_flicker;
mod mvfg;
pub mod nr;
/// Runtime `NVTEX1` final-form texture store reader and request-log recorder (default-OFF).
pub mod nvtex_store;
mod ownedslab;
pub mod pager;
mod pagetable;
/// What ends the host's render passes, counted.
#[cfg(feature = "diagnostics")]
mod passes;
#[cfg(feature = "diagnostics")]
pub mod passrec;
pub mod pieces;
mod pix;
mod placedrt;
mod poolheap;
mod present_queue;
pub mod qa_remote;
mod ramtrim;
pub mod reverse_va;
mod rr_sun;
pub mod rrdecode;
pub mod rrhit;
pub mod rrraw;
/// Diagnostics: what each host descriptor shows, and those that show a destroyed object.
mod shows;
pub mod slfg;
pub mod slot_census;
/// The title's freed view slots, held back from its pool while lists in flight can name them.
pub mod slotfree;
mod sparse;
mod submitzones;
/// Diagnostics: the slots a material's texture-index table names, by what each names.
#[cfg(feature = "diagnostics")]
pub mod tableslots;
mod texheap;
mod ui_half;
pub mod uma_harvest;
mod untile_sw4kb;
pub mod xefg;
pub mod xess;
#[cfg(feature = "diagnostics")]
pub use copystat::Counting;
mod cullfirst;
pub mod descriptor;
pub mod device;
mod draw;
pub use draw::set_defer_heap_pass;
mod perf_flags;
pub use perf_flags::opt_fence_wait;
pub mod cardzones;
pub mod dxgi;
pub mod fence;
mod fillclose;
mod finals;
mod formatviews;
pub mod frame;
mod hags;
pub use hags::scheduling_requested as hags_scheduling_requested;
pub mod bug_bundle;
mod burst_diff;
mod halves;
pub mod hdr;
pub mod hdrauto;
pub mod hdrshot;
mod host;
pub(crate) mod hudless;
mod mini_pix;
pub mod monitor;
mod runtime_truth;
pub mod tonemap;
pub use host::probe_primary_gpu;
mod indirect;
pub mod list;
#[cfg(feature = "diagnostics")]
mod loopreport;
pub mod nvapi;
pub mod object;
mod output_mode;
mod outputrate;
pub mod overlay;
pub mod pacing;
pub mod pipeline;
mod primitive;
pub mod progress;
pub mod query;
pub mod queue;
mod queues;
pub mod reflex;
pub mod regions;
mod residency;
pub mod resource;
pub mod root;
pub mod rootsize;
mod rt;
pub mod sga_bridge;
mod t4;
mod uber_dump;
mod uber_guard;
mod uber_spec;
pub use host::{adapter_info, host_started, log_native_fence_wait_summary};
mod flicker;
mod flicker_indirect;
mod memory;
#[cfg(feature = "diagnostics")]
mod nullviews;
#[cfg(feature = "diagnostics")]
mod pickwatch;
pub mod planes;
mod safecopy;
pub mod sampler;
pub mod shader_cache;
pub mod shader_replace;
mod shadow;
pub mod sharpen;
pub mod signature;
#[cfg(feature = "diagnostics")]
mod skinstat;
mod staging;
mod stall;
pub mod streamed;
pub mod sysprobe;
pub mod tablefill;
mod tdr;
pub mod texevents;
#[cfg(feature = "diagnostics")]
mod texlevels;
mod texture;
mod titleviews;
mod viking_drop;
mod vmcalls;
mod w4;
mod watch;
pub mod wcdemand;
pub mod wcheap;
#[cfg(feature = "diagnostics")]
mod writers;

pub use host::{
    alt_enter, explicit_sync_interval, gameplay_ready, gameplay_t0_instant, gameplay_t0_qpc,
    menu_accept_window, on_alt_enter, on_every_report, on_failure, on_frame_present,
    on_frame_thread, on_pgo_reset, on_report, record_bench_input_activity, set_borderless,
    set_sync_interval, set_vsync, world_entered,
};
pub use hostmem::title_wc_heap;
pub use output_mode::{set_default_present_cap, set_present_size};
pub use titleviews::title_memory_view;
/// For the runtime's changes of mapping (`velo-hle` xmem): `f`, a call
/// that maps (`unmap` false) or takes away (true) a view of title memory,
/// timed with our own memory-map calls in diagnostics builds.
pub fn mapping_call<T>(unmap: bool, callback: impl FnOnce() -> T) -> T {
    let _zone = if unmap {
        velo_tracy::zone!("title memory: unmap a view")
    } else {
        velo_tracy::zone!("title memory: map a view")
    };
    vmcalls::timed(callback, |_| {
        if unmap {
            vmcalls::Vm::Unmap
        } else {
            vmcalls::Vm::Map
        }
    })
}
/// The runtime's memory-map calls other than mapping a view into a
/// placeholder and taking one away ([`mapping_call`]).
#[derive(Clone, Copy)]
pub enum MappingCall {
    /// Splitting a placeholder around a range before mapping a view there,
    /// or joining the placeholders a range lies over.
    Split,
}
/// For the runtime's other memory-map calls: `f`, a call of kind `kind`,
/// timed with our own memory-map calls in diagnostics builds; `ok` says
/// whether it did what it was asked (a split that failed is counted apart).
pub fn mapping_call_of<T>(
    category: MappingCall,
    callback: impl FnOnce() -> T,
    succeeded: impl FnOnce(&T) -> bool,
) -> T {
    let _zone = match category {
        MappingCall::Split => velo_tracy::zone!("title memory: split a placeholder"),
    };
    vmcalls::timed(callback, |r| match category {
        MappingCall::Split if succeeded(r) => vmcalls::Vm::Split,
        MappingCall::Split => vmcalls::Vm::SplitFailed,
    })
}
/// Diagnostics, for the runtime's changes of mapping: counts `n` under
/// `what` (0 scattered mappings, 1 their pages, 2 their runs of addresses
/// that follow one another, 3 pages mapped where they are shown already,
/// 4 placeholder splits not made as the range was known to be one
/// placeholder, 5 of those mappings failing all the same).
pub fn mapping_note(subject: usize, number: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_note(subject, number);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (subject, number);
}
/// Where a change of title memory's mapping comes from ([`mapping_change`]).
#[derive(Clone, Copy)]
pub enum MappingOrigin {
    /// `XMemMapPhysicalPages` called by `XMemMapPhysicalPagesScatter`, page
    /// by page.
    Scatter,
    /// `XMemMapPhysicalPages` called by the title, returning to `at`; the
    /// title's image is at `image` (0 unknown).
    Title { at: usize, image: usize },
}
/// Diagnostics: one change of title memory's mapping from `origin`, mapping
/// (`map`) or clearing `pages` pages.
pub fn mapping_change(origin: MappingOrigin, mapping: bool, pages: u64) {
    #[cfg(feature = "diagnostics")]
    vmcalls::mapping_change(origin, mapping, pages);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (origin, mapping, pages);
}
pub use watch::{
    ViewShort, kernel_write_begins, kernel_wrote, storage_wrote, title_memory_reading,
    title_memory_remapped, title_memory_remapping, title_memory_view_again, title_memory_view_call,
    title_memory_view_cut, title_memory_view_short,
};

pub mod hud_layout;

/// Drains and joins the async 5-second frame-meter writer thread (if active)
/// and logs final descriptor contention stats before process exit.
pub fn finish_meter_reports() {
    host::finish_meter_reports_then(|| {
        descriptor::log_read_record_stats(true);
        rt::log_shutdown_stats();
    });
}

/// Logs final ray-tracing opt-in telemetry (`VELO_PTLAS` / `VELO_ASYNC_BLAS`) once at shutdown.
pub fn log_rt_shutdown_stats() {
    rt::log_shutdown_stats();
}

#[cfg(test)]
#[test]
fn submit_and_present_pgo_boundaries_preserve_zen5_l1i_budget() {
    // The release PDB checks the actual lengths. These boundaries keep
    // LLVM from folding submission and present phases back into one body.
    for (source, declarations) in [
        (
            include_str!("host.rs"),
            &[
                "    fn submit_held<'a>(",
                "    fn begin_submission(",
                "    fn send_open_buffer_objects(",
                "    fn collect_flight_writes(",
                "    fn ask_submission_watches(",
                "    fn prepare_submission_lists<'a>(",
                "    fn send_submission_textures(",
                "    fn send_submission_buffers(",
                "    fn record_submission_compaction(",
                "    fn send_late_submission(",
                "    fn run_synchronous_groups(",
                "    fn frame(&mut self, window: HWND)",
                "    fn report_second(",
                "    fn report_submission_counters(",
                "fn lander(",
                "fn late_helper(",
                "    fn relay_land(",
                "    fn relay_copy_back(",
                "    fn relay_card_back(",
                "    fn relay_card_inflight(",
                "    pub(crate) fn present(",
                "    fn resize_presenter(",
                "    fn present_plain(",
                "    fn execute_own(",
            ][..],
        ),
        (
            include_str!("rt.rs"),
            &[
                "fn record_jobs(",
                "fn reuse_job_indices(",
                "fn prevalidate_rt_builds(",
                "fn decode_job_inputs(",
                "fn translate_job_instances(",
                "fn plan_job_builds(",
                "fn prepare_job_build_barriers(",
                "fn finish_instance_inputs(",
                "fn try_record_t4_jobs(",
                "fn regenerate_job_instances(",
                "fn record_direct_job_builds(",
            ],
        ),
        (include_str!("list.rs"), &["pub(crate) fn recycle("]),
        (
            include_str!("queue.rs"),
            &["pub(crate) fn release_held(", "fn drain_held("],
        ),
        (include_str!("overlay/painted.rs"), &["fn paint_loop("]),
        (
            include_str!("overlay/painted/small.rs"),
            &["pub(super) fn paint("],
        ),
        (
            include_str!("overlay/painted/canvas.rs"),
            &["    pub fn text("],
        ),
        (
            include_str!("dlssfg.rs"),
            &[
                "pub(crate) fn present(",
                "fn make_feature(",
                "fn make_ngx(",
                "    fn run(",
                "    fn pictures_for(",
                "fn give_up(",
                "fn switch(",
            ],
        ),
        (include_str!("framewarp.rs"), &["    pub fn new("]),
    ] {
        for declaration in declarations {
            let preceding = source.split_once(declaration).expect(declaration).0;
            assert!(
                preceding
                    .lines()
                    .rev()
                    .map(str::trim)
                    .take_while(|text_line| text_line.starts_with("#["))
                    .any(|text_line| text_line == "#[inline(never)]"),
                "{declaration}",
            );
        }
    }
}
