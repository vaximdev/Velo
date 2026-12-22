use crate::copyback;
use crate::hair;
use crate::heap_events;
use crate::hooks;
use crate::hud_virtual;
use crate::jobpool;
use crate::letterbox;
use crate::mips;
use crate::mods::DeferredMods;
use crate::parse_budget_mb;
use crate::pieces;
use crate::poolfix;
use crate::poolfull;
use crate::rain;
use crate::spawn_spot;
use crate::subrender;
use crate::title_opt;
use crate::tupdate_trace;
use crate::vehfree;
use crate::weather;
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Condvar;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::thread;
use std::thread::Builder;
use std::thread::JoinHandle;
use std::thread::ThreadId;
use std::time::Duration;
use velo_core::Config;
use velo_core::NATIVE_OUTPUT;
use velo_core::flight;
use velo_core::phase;
use velo_game::KNOWN_BUILDS;
use velo_game::prompts;
use velo_gpu::bug_bundle;
use velo_gpu::gut_uma;
use velo_gpu::hdrauto;
use velo_gpu::monitor;
use velo_gpu::nvtex_store;
use velo_gpu::overlay::ingame;
use velo_gpu::qa_remote;
use velo_gpu::shader_cache;
use velo_gpu::shader_cache::EXIT_FLUSH_TIMEOUT;
use velo_gpu::slot_census;
use velo_gpu::uma_harvest;
use velo_hle::achievements;
use velo_hle::achievements::AchievementsConfig;
use velo_hle::cardmem;
use velo_hle::console;
use velo_hle::crashguard;
use velo_hle::ffx::Library;
use velo_hle::fsr;
use velo_hle::joinwake;
use velo_hle::mapmouse;
use velo_hle::modules::bink::SkipMovies;
use velo_hle::modules::d3d12x;
use velo_hle::modules::d3d12x::shader_replace;
use velo_hle::modules::dstorage;
use velo_hle::modules::files;
use velo_hle::modules::gameinput::DUALSENSE_MOD;
use velo_hle::modules::kernel;
use velo_hle::modules::lifecycle;
use velo_hle::modules::placement;
use velo_hle::modules::xmem;
use velo_hle::mousehook;
use velo_hle::native_pause;
use velo_hle::recguard;
use velo_hle::runtime;
use velo_hle::runtime::Title;
use velo_hle::scriptevents;
use velo_hle::settings::audit;
use velo_hle::settings::inbox;
use velo_hle::settings::velo_config::HEATWAVE_SKIP_HASHES;
use velo_hle::settings::velo_config::StartupEnv;
use velo_hle::settings::velo_config::VeloDocument;
use velo_hle::spin_floor;
use velo_hle::vehicle;
use velo_hle::water_order;
use velo_hle::xess;
use velo_loader::LoadedImage;
use velo_recomp::mem::Callbacks;
use velo_recomp::sga_live;
use velo_recomp::sga_record;
use velo_recomp::sga_record::Bridge;
use velo_recomp::sga_step3;
use velo_recomp::sga_step3::Step3Bridge;
use velo_recomp::sga_step4;
use velo_recomp::sga_step4::Step4Bridge;
use velo_recomp::sga_step4b;
use velo_recomp::sga_step4b::Step4bBridge;
use velo_recomp::tupdate;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

mod tree_quality;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetThreadExecutionState(flags: u32) -> u32;
}

#[cfg(windows)]
const ES_CONTINUOUS: u32 = 0x8000_0000;

#[cfg(windows)]
struct KeepDisplayAwake(u32);

#[cfg(windows)]
impl KeepDisplayAwake {
    fn begin() -> Self {
        const ES_SYSTEM_REQUIRED: u32 = 1;
        const ES_DISPLAY_REQUIRED: u32 = 2;
        // SAFETY: valid Windows execution state flags on the calling thread.
        Self(unsafe {
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
        })
    }
}

#[cfg(windows)]
impl Drop for KeepDisplayAwake {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: restores the execution state of the same thread.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | self.0) };
        }
    }
}

/// # Safety
/// The known title image must remain mapped at `base` and be idle during install.
pub(crate) unsafe fn install_spin_and_recomp(digest: &str, base: usize, size: usize) {
    // Claim the lock, queue and frameheap before opt-in recomp checks live entries.
    hooks::spin_fixes(digest, base);
    unsafe { sga_record::apply_asked(base, size, Some(sga_record_bridge())) };
    unsafe { sga_step3::apply_asked(base, size, Some(sga_step3_bridge())) };
    unsafe { sga_step4::apply_asked(base, size, Some(sga_step4_bridge())) };
    unsafe { sga_step4b::apply_asked(base, size, Some(sga_step4b_bridge())) };
    // SAFETY: same mapped image and startup window as the host hooks.
    unsafe { velo_recomp::apply_asked(base, size, 0, 256, mem_callbacks()) };
}

fn mem_callbacks() -> Callbacks {
    if !gut_uma::on() {
        return Callbacks::default();
    }
    Callbacks {
        on_place: gut_uma::title_place as *const () as usize,
        on_release: gut_uma::title_release as *const () as usize,
        ..Callbacks::default()
    }
}

fn sga_record_bridge() -> Bridge {
    use std::ffi::c_void;
    use velo_gpu::sga_bridge as gpu;
    use velo_recomp::sga_record as sga;

    const {
        assert!(size_of::<sga::IndexBufferView>() == size_of::<gpu::IndexBufferView>());
        assert!(align_of::<sga::IndexBufferView>() == align_of::<gpu::IndexBufferView>());
        assert!(size_of::<sga::VertexBufferView>() == size_of::<gpu::VertexBufferView>());
        assert!(align_of::<sga::VertexBufferView>() == align_of::<gpu::VertexBufferView>());
    }

    unsafe extern "system" fn ia_set_index_buffer(
        list: *mut c_void,
        resource_view: *const sga::IndexBufferView,
    ) {
        unsafe { gpu::ia_set_index_buffer(list, resource_view.cast()) }
    }

    unsafe extern "system" fn ia_set_vertex_buffers(
        list: *mut c_void,
        start_slot: u32,
        total: u32,
        views: *const sga::VertexBufferView,
    ) {
        unsafe { gpu::ia_set_vertex_buffers(list, start_slot, total, views.cast()) }
    }

    sga::Bridge {
        draw_instanced: gpu::draw_instanced,
        draw_indexed_instanced: gpu::draw_indexed_instanced,
        dispatch: gpu::dispatch,
        dispatch_mesh: gpu::dispatch_mesh,
        execute_indirect: gpu::execute_indirect,
        ia_set_primitive_topology: gpu::ia_set_primitive_topology,
        ia_set_index_buffer,
        ia_set_vertex_buffers,
        om_set_stencil_ref: gpu::om_set_stencil_ref,
        rs_set_shading_rate_image: gpu::rs_set_shading_rate_image,
        set_pipeline_state: gpu::set_pipeline_state,
        set_compute_root_signature: gpu::set_compute_root_signature,
        set_root_descriptor_table: gpu::set_root_descriptor_table,
        set_root_constants: gpu::set_root_constants,
        set_root_view: gpu::set_root_view,
    }
}

fn sga_step3_bridge() -> Step3Bridge {
    use std::ffi::c_void;
    use velo_gpu::sga_bridge as gpu;
    use velo_recomp::sga_step3 as sga;

    const {
        assert!(size_of::<sga::BarrierGroup>() == size_of::<gpu::BarrierGroup>());
        assert!(align_of::<sga::BarrierGroup>() == align_of::<gpu::BarrierGroup>());
    }

    unsafe extern "system" fn barrier_groups(
        list: *mut c_void,
        total: u32,
        groups: *const sga::BarrierGroup,
    ) {
        unsafe { gpu::barrier_groups(list, total, groups.cast()) }
    }

    sga::Step3Bridge {
        close: gpu::close,
        reset_x: gpu::reset_x,
        copy_resource_x: gpu::copy_resource_x,
        barrier_groups,
    }
}

fn sga_step4_bridge() -> Step4Bridge {
    use velo_gpu::sga_bridge as gpu;

    Step4Bridge {
        set_descriptor_heaps: gpu::set_descriptor_heaps,
        set_packed_state: gpu::set_packed_state,
        pipeline_sync: gpu::pipeline_sync,
        register_allocator: gpu::register_allocator,
        create_command_allocator: gpu::create_command_allocator,
        create_descriptor_heap: gpu::create_descriptor_heap,
        descriptor_increment: gpu::descriptor_increment,
        create_fence: gpu::create_fence,
        create_query_heap: gpu::create_query_heap,
        create_committed_resource: gpu::create_committed_resource,
        heap_cpu_start: gpu::heap_cpu_start,
        heap_gpu_start: gpu::heap_gpu_start,
        release: gpu::release,
    }
}

fn sga_step4b_bridge() -> Step4bBridge {
    use velo_gpu::sga_bridge as gpu;

    Step4bBridge {
        constant_buffer_view: gpu::create_constant_buffer_view,
        shader_resource_view: gpu::create_shader_resource_view,
        unordered_access_view: gpu::create_unordered_access_view,
        render_target_view: gpu::create_render_target_view,
        depth_stencil_view: gpu::create_depth_stencil_view,
        copy_descriptors: gpu::copy_descriptors_simple,
        sampler: gpu::create_sampler,
        placed_shader_resource_view: gpu::create_placed_shader_resource_view,
        placed_unordered_access_view: gpu::create_placed_unordered_access_view,
        placed_resource: gpu::create_placed_resource,
    }
}

fn is_native_ultrawide(res: (u32, u32)) -> bool {
    matches!(
        res,
        (1920, 1200)
            | (2560, 1080)
            | (2560, 1600)
            | (3440, 1440)
            | (3840, 1600)
            | (5120, 1440)
            | (5120, 2160)
    )
}

fn should_auto_enable_virtual_hud(resource: (u32, u32), series_s: bool, digest: &str) -> bool {
    u64::from(resource.0) * 9 < u64::from(resource.1) * 16
        && !series_s
        && hud_virtual::supports(digest)
}

pub fn run(
    executable: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Option<Console>,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_arguments: &[String],
    deferred_mods: DeferredMods,
) -> Result<()> {
    use std::sync::Arc;
    use velo_hle::{HleResolver, HostPolicy};
    use velo_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // A title that relaunched itself: the old process must be gone first.
    lifecycle::wait_for_previous();
    let config = Config::load()?;
    let initial =
        fs::read(executable).with_context(|| format!("reading {}", executable.display()))?;
    let prepared = velo_loader::prepare(&initial)?;
    let digest = prepared.original_hash.to_hex();
    let build = velo_game::identify(&digest);
    match build {
        Some(build) => println!("build          {} ({digest})", build.label),
        None => println!("build          unknown ({digest})"),
    }

    let title_folder = executable.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        fs::read_to_string(title_folder.join("MicrosoftGame.config")).unwrap_or_default();
    let title = Title::from_manifest(&manifest);
    let settings = config
        .data_dir
        .join(format!("{:08X}", title.id))
        .join("settings.ini");
    let keep = velo_hle::settings::layer_value(&settings, "keep_graphics_pipelines");
    let keep_environment = env::var_os("VELO_KEEP_GRAPHICS_PIPELINES");
    d3d12x::configure_graphics_pipeline_residency(keep_graphics_pipelines(
        keep_environment.as_deref(),
        keep.as_deref(),
    ));
    if let Some(build) = build {
        let random_seed = build.seed_pipelines;
        d3d12x::seed_pipelines(random_seed.drawn, random_seed.quads);
    }
    let images = config.cache_subdir("images")?;
    d3d12x::use_shader_cache(
        config.cache_subdir("shaders")?,
        pipelines_dir(&config, &settings)?,
    );
    // Our replacement shaders, before the title starts.
    shader_replace::open().map_err(anyhow::Error::msg)?;
    // DirectStorage's decoded results, beside the translations.
    dstorage::use_cache(config.cache_subdir("dstorage")?);
    let picture = velo_loader::load(&prepared, &images)?;
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`velo_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) =
        velo_loader::watchdog_heartbeat(picture.base(), &prepared.original_hash)
    {
        d3d12x::feed_watchdog_at(heartbeat);
    }
    let original_hash = prepared.original_hash;
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    runtime::set_main_image(picture.base());
    runtime::set_image_path(picture.base(), executable);
    kernel::set_title_args(executable, title_arguments);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        picture.base(),
        picture.info().image_base
    );
    spin_floor::configure();
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let desired = |library: &str| title_dll(&resolver.host, library);
    let storage = config.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    files::mount_at('G', title_folder);
    let temporary = config.data_subdir(&format!("{:08X}/temp", title.id))?;
    files::mount_at('T', &temporary);
    runtime::set_title(Title { storage, ..title });
    // The command line's console, else the one chosen in the settings menu
    // (kept beside the settings file), else Series X.
    let chosen = velo_hle::settings::chosen_console(&runtime::title().settings_file());
    velo_hle::settings::console_from_command_line(console.is_some());
    let console = console.unwrap_or(if chosen == Some(true) {
        Console::SeriesS
    } else {
        Console::SeriesX
    });
    console::set(match console {
        Console::SeriesX => velo_hle::console::Console::SeriesX,
        Console::SeriesS => velo_hle::console::Console::SeriesS,
    });
    println!("console        {}", console::current().name());
    cardmem::ask(card_budget.map(|megabytes| megabytes << 20));
    let dlls = velo_loader::load_title_dlls(picture.info(), title_folder, &images, &desired)?;
    for (name, library) in &dlls {
        println!("title dll      {name} at {:#x}", library.base());
        runtime::set_image_path(library.base(), &title_folder.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // VELO_SKIP_BINK / VELO_SKIP_INTRO ask for it (bound as before otherwise).
    let with_dlls = SkipMovies { inner: &with_dlls };
    let show = |name: &str, summary: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            summary.hle,
            summary.host,
            summary.title,
            summary.missing.len()
        );
        for item in &summary.missing {
            println!("  missing      {}!{}", item.dll, item.symbol);
        }
    };
    for (name, library) in &dlls {
        show(name, library.bind_imports(&with_dlls, policy)?);
    }
    let executable_name = executable.file_name().unwrap_or_default().to_string_lossy();
    show(&executable_name, picture.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    #[cfg(windows)]
    let _display_awake = KeepDisplayAwake::begin();
    {
        use crate::prompt_switch::{self, Selection};
        use velo_game::prompts::{Style, hook::Looks};
        let chosen_mode = match prompt_switch::selection(env::var("VELO_PROMPTS").ok().as_deref()) {
            Selection::Live => 0,
            Selection::Stock => 1,
            Selection::Pinned(Style::PlayStation) => 2,
            Selection::Pinned(Style::KeyCaps) => 3,
            Selection::Pinned(Style::Steam) => 4,
        };
        velo_game::prompts::hook::set_mode(chosen_mode);
        let looks = Looks::Live(Box::new(prompt_switch::follow_inputs(auto_prompt_style())));
        if velo_hle::modules::gameinput::mouse::mnk_enabled() {
            prompts::use_bound_keys(velo_hle::modules::gameinput::mouse::bound_keys());
        }
        if let Some(this_build) = build {
            match unsafe {
                velo_game::prompts::hook::install(&picture, this_build.key_prompts, looks)
            } {
                Ok(()) => println!("prompts        live button prompts: hook placed"),
                Err(rejected) => println!("prompts        live button prompts: {rejected}"),
            }
        }
        if DUALSENSE_MOD
            .iter()
            .any(|name| deferred_mods.contains_library(name))
        {
            velo_hle::modules::gameinput::defer_dualsense_haptics_to_mod();
        }
        velo_hle::modules::gameinput::install_dualsense_triggers();
    }
    if build.is_some_and(|build| build.blake3 == KNOWN_BUILDS[0].blake3) {
        // SAFETY: the recognized title image is mapped and has not started yet.
        let events = unsafe { scriptevents::install(&picture) };
        if let Err(why) = install_pause_after_dispatcher(events, || {
            // SAFETY: the recognized title image is mapped and has not started yet.
            unsafe { native_pause::install(&picture) }
        }) {
            tracing::warn!(why, "pause menu: installation skipped");
        }
    }
    // Reserve a virtual-only cushion below 4 GiB before the host D3D12 device
    // (e.g. AMD `amdxc64.dll`) is created, so the title's 32-bit descriptor
    // heap reservation always fits.
    xmem::reserve_low4g_cushion();
    gut_uma::protect_low_4gib(
        xmem::low4g_window().map(|(location, length)| (location as u64, length as u64)),
    );
    // Release DualSense adaptive triggers and stop pad rumble if `run` returns
    // normally or unwinds after startup.
    struct PadReleaseGuard;
    impl Drop for PadReleaseGuard {
        fn drop(&mut self) {
            velo_hle::modules::gameinput::shutdown();
        }
    }
    let _pad_release = PadReleaseGuard;
    struct HdrAutoGuard;
    impl Drop for HdrAutoGuard {
        fn drop(&mut self) {
            hdrauto::restore();
        }
    }
    hdrauto::start();
    let _hdr_auto = HdrAutoGuard;
    struct SessionTelemetry;
    impl Drop for SessionTelemetry {
        fn drop(&mut self) {
            velo_gpu::log_native_fence_wait_summary();
            velo_gpu::log_rt_shutdown_stats();
            slot_census::finish();
            uma_harvest::finish();
            gut_uma::finish();
            dstorage::log_low_io_priority_summary();
            nvtex_store::shutdown();
            sga_live::log_exit_summary();
        }
    }
    let _session_telemetry = SessionTelemetry;
    // Which processors title threads run on, before anything starts one.
    placement::start();
    // The settings file before the hooks that read it.
    velo_hle::settings::load(runtime::title().settings_file());
    inbox::start();
    let series_s = matches!(console, Console::SeriesS);
    let resolved_resource = velo_hle::settings::requested_resolution().or_else(|| {
        let (w, h) = monitor::chosen_physical_size()?;
        let clamped = resolve_match_monitor(w, h, series_s);
        velo_hle::settings::set_match_monitor_resolution(clamped);
        d3d12x::set_default_present_cap(clamped.0, clamped.1);
        velo_gpu::set_present_size(clamped.0, clamped.1);
        println!(
            "resolution     match_monitor: {}x{} (monitor {}x{})",
            clamped.0, clamped.1, w, h
        );
        Some(clamped)
    });
    if let Some(resource) = resolved_resource {
        if is_native_ultrawide(resource) {
            if should_auto_enable_virtual_hud(resource, series_s, &digest) {
                d3d12x::enable_auto_virtual_hud();
            }
            let legacy = if d3d12x::virtual_hud() {
                anyhow::ensure!(!series_s, "experimental virtual HUD requires Series X");
                let size = d3d12x::selected_virtual_size(resource)
                    .context("HUD dimensions exceed supported texture limits")?;
                hud_virtual::install(picture.base(), &digest, &initial, resource)?;
                size
            } else {
                (3840, 2160)
            };
            // SAFETY: the mapped image is live and no title thread has started.
            unsafe {
                hooks::ultrawide_output(&digest, picture.base(), series_s, resource, legacy)?
            };
            let _ = NATIVE_OUTPUT.set(resource);
            println!(
                "resolution     native SDR display mode {}x{}",
                resource.0, resource.1
            );
        } else {
            hooks::ui_pool_for_resolution(&digest, picture.base(), series_s, resource);
        }
    } else if series_s {
        d3d12x::set_default_present_cap(1920, 1080);
    }
    drop(initial);
    gut_uma::arm();
    velo_loader::report_crashes();
    velo_loader::log_crashes_to(temporary.with_file_name("crashes.log"));
    kernel::report_host_aborts();
    runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    d3d12x::stacks_at_stall(velo_loader::dump_stacks);
    phase::init();
    flight::init();
    velo_loader::start_rea_profiler(picture.base(), picture.info().size_of_image as usize);
    slot_census::set_title(picture.base(), picture.info().size_of_image as usize);
    uma_harvest::start();
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    subrender::recording_threads(&digest, picture.base());
    bvh_builder(&picture, &digest)?;
    hooks::constant_uploads(&digest, picture.base());
    hooks::fence_wait(&digest, picture.base());
    hooks::audio_mix_unlock(&digest, picture.base());
    hooks::capacities(&digest, picture.base());
    hooks::range_allocator(&digest, picture.base());
    // More parallel-for batch contexts (prevents `int3` at title+0x8F67E7, VELO_JOBPOOL_SCALE=4)
    // and vehicle pool free-list cycle/OOB guards (prevents 30 s watchdog freeze, VELO_VEH_FREELIST_GUARD).
    jobpool::install(&digest, picture.base());
    poolfix::install(&digest, picture.base());
    poolfull::install(&digest, picture.base());
    vehfree::install(
        &digest,
        picture.base(),
        picture.info().size_of_image as usize,
    );
    pieces::install(&digest, picture.base()).map_err(anyhow::Error::msg)?;
    hooks::stream_pager(
        &digest,
        picture.base(),
        stream_budget.map(|megabytes| megabytes << 20),
    )
    .map_err(anyhow::Error::msg)?;
    mips::install(&digest, picture.base()).map_err(anyhow::Error::msg)?;
    hooks::streamed_final(&digest, picture.base());
    // Join wake verifies the stock wake entry before reflex detours it.
    let known = velo_game::hooks::hooks(&digest).is_some();
    let image_size = picture.info().size_of_image as usize;
    let trace_jobs = tupdate_trace::install(
        &digest,
        picture.base(),
        image_size,
        temporary.with_file_name("tupdate-jobs.tsv"),
    );
    if trace_jobs {
        tupdate_trace::install_push_observers(picture.base(), image_size);
        velo_hle::on_frame_present(|interval, draws| {
            tupdate_trace::frame(interval, draws);
            inbox::poll_present();
            qa_remote::set_inbox_seq(inbox::last_inbox_seq());
        });
    } else {
        velo_hle::on_frame_present(|interval, draws| {
            velo_loader::rea_profiler_frame(interval, draws);
            inbox::poll_present();
            qa_remote::set_inbox_seq(inbox::last_inbox_seq());
        });
    }
    unsafe {
        joinwake::install(
            &digest,
            picture.base(),
            image_size,
            trace_jobs.then_some(tupdate_trace::descriptor_wait),
        )
    };
    if trace_jobs && joinwake::descriptor_wait_requested() && !joinwake::descriptor_wait_installed()
    {
        tupdate_trace::install_descriptor_wait(picture.base(), image_size);
    }
    hooks::render_phases(&digest, picture.base());
    hooks::render_phases_create(&digest, picture.base());
    hooks::reflex(&digest, picture.base(), trace_jobs, known);
    hooks::global_tables(&digest, picture.base());
    hooks::descriptor_tables(&digest, picture.base());
    hooks::wcheap_final(&digest, picture.base());
    dlss(&digest, &picture)?;
    if d3d12x::virtual_hud()
        && let Some(chosen_mode) =
            velo_game::hooks::hooks(&digest).and_then(|hooks| hooks.upscaler_mode)
        && let Some(&output) = NATIVE_OUTPUT.get()
        && hooks::frame_reset_for_hud(picture.base(), &chosen_mode)
    {
        hud_virtual::configure_live(
            picture.base(),
            picture.base() + chosen_mode.reset_request,
            output,
        );
    }
    hooks::ultra_plus_structures(&digest, picture.base());
    velo_hle::settings::set_tree_quality_hook(unsafe { tree_quality::install(&digest, &picture)? });
    hooks::view_pool_free(&digest, picture.base());
    hooks::stream_band_choice(&digest, picture.base());
    hooks::settings(&digest, picture.base());
    hooks::lod_scale(&digest, picture.base());
    hooks::rt_ultra(&digest, picture.base())?;
    hooks::first_person(&digest, picture.base());
    hooks::turn_limit(&digest, picture.base());
    hooks::dyn_compaction(&digest, picture.base());
    hooks::tlas_audit(&digest, picture.base());
    letterbox::install(
        &digest,
        picture.base(),
        picture.info().size_of_image as usize,
    );
    hooks::aim_vignette(&digest, picture.base());
    hooks::rain_height_range(&digest, picture.base());
    spawn_spot::install(&digest, picture.base(), &deferred_mods);
    weather::install(&digest, picture.base());
    rain::install(
        &digest,
        picture.base(),
        picture.info().size_of_image as usize,
        weather::installed(),
    );
    // The mouse on the world map (build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { mapmouse::install(picture.base()) };
    // The water disturbers' order against their rotation (VELO_WATER_DISTURBER_ORDER,
    // build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe {
        water_order::install(
            &digest,
            picture.base(),
            picture.info().size_of_image as usize,
        )
    };
    copyback::install(&digest, picture.base()).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "diagnostics")]
    hooks::mip_counts(&digest, picture.base());
    hooks::mip_lower_caps_observe(&digest, picture.base());
    #[cfg(feature = "diagnostics")]
    hooks::speech(&digest, picture.base());
    hooks::video_planes(&digest, picture.base());
    heap_events::heap_events(&digest, picture.base());
    // Direct 1:1 mouse camera (`VELO_MOUSE_CAMERA=direct`), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { mousehook::install(picture.base()) };
    // Keyboard driving and the vehicle camera auto-center switch (both opt-in).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { vehicle::install(&digest, picture.base()) };
    // Null-vtable child entity guard (0xC0000005 read 0x28; VELO_CHILD_GUARD=0 disables).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crashguard::install(&digest, picture.base()) };
    // 16-bit record-set overflow guard (byte-verified retail build only; VELO_RECSET_GUARD=0 disables).
    {
        let size = image_size;
        // SAFETY: mapped title image of `size` bytes; no title thread runs yet.
        unsafe { recguard::install(picture.base(), size, known) };
        hair::install(picture.base(), size);
        if known {
            // SAFETY: mapped known image, before any title thread runs.
            unsafe { install_spin_and_recomp(&digest, picture.base(), size) };
            // Direct guest engine CPU optimizations (content-keyed L1 PSO cache + teardown hook,
            // 44-site byte-verified CAS->lock add/xadd, 0x4d9f200 div4->shr2, fast tanf,
            // 0x4da9ec0 AVX2 scan; each independently toggleable via VELO_* env vars).
            title_opt::install(&digest, picture.base(), picture.info());
            // SAFETY: all other host CPU hooks are placed and no guest code runs.
            unsafe { tupdate::install(picture.base(), size) };
        }
    }
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_folder.to_owned(),
        cache_dir: images,
        policy,
        mapped: Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|error| format!("{error:#}"))
    }));
    // CPUID-aware console instruction patching (auto-enabled on Intel / non-Zen CPUs lacking
    // hardware clzero/mwaitx; cleanly skipped on AMD Zen CPUs with native hardware support).
    lifecycle::log_at_exit(velo_loader::patches_start(picture.base()));
    lifecycle::log_at_exit(sga_live::log_exit_summary);
    // Title image writes are complete. These mods can now install their hooks.
    deferred_mods.load();
    // Start only after setup succeeds, immediately before title code runs.
    // Dropped & joined before `image` is unloaded (#2248).
    let picture = Arc::new(picture);
    velo_loader::report_fixup_misses(picture.base(), &original_hash);
    velo_loader::know_watchdog_kills(picture.base(), &original_hash);
    let _title_watchdog = quiet_title_watchdog(picture.base(), &original_hash);
    // SAFETY: imports are bound; from here on we run title code.
    let start = if trace_jobs {
        tupdate_trace::start_main
    } else {
        placement::title_thread
    };
    let main = unsafe { picture.clone().spawn_main(dlls, start)? };
    let result = main.join();
    if trace_jobs {
        tupdate_trace::exit();
    }
    let code = result.map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    drop(_title_watchdog);
    let _ = shader_cache::flush_timeout(EXIT_FLUSH_TIMEOUT);
    println!("title exited with {code}");
    Ok(())
}

/// The folder compiled pipelines are kept in: `VELO_PIPELINE_CACHE_DIR`,
/// else `pipeline_cache_dir` of the title's settings file (read here, before
/// the title starts), else the cache's `pipelines`. A folder asked for that
/// is inside the source tree or cannot be made is said once, and the
/// cache's is used.
fn pipelines_dir(cfg: &Config, settings: &Path) -> Result<PathBuf> {
    use velo_core::config::{PipelinesFrom, cache_dir_at, pipelines_override};
    let setting = velo_hle::settings::layer_value(settings, "pipeline_cache_dir");
    let environment = env::var_os("VELO_PIPELINE_CACHE_DIR");
    if let Some((dir, from)) = pipelines_override(environment.as_deref(), setting.as_deref()) {
        let by = match from {
            PipelinesFrom::Env => "VELO_PIPELINE_CACHE_DIR".to_owned(),
            PipelinesFrom::Settings => format!("pipeline_cache_dir in {}", settings.display()),
        };
        match cache_dir_at(&dir) {
            Ok(dir) => {
                let fixed = from == PipelinesFrom::Env
                    && pipelines_override(None, setting.as_deref()).is_some();
                println!(
                    "pipelines      kept in {} (from {by}){}",
                    dir.display(),
                    if fixed {
                        "; fixed by the environment: pipeline_cache_dir (VELO_PIPELINE_CACHE_DIR)"
                    } else {
                        ""
                    }
                );
                return Ok(dir);
            }
            Err(e) => tracing::warn!(
                "pipeline cache: {} (from {by}) cannot be used ({e:#}); the cache's pipelines folder is used",
                dir.display()
            ),
        }
    }
    cfg.cache_subdir("pipelines")
}

fn keep_graphics_pipelines(environment: Option<&std::ffi::OsStr>, setting: Option<&str>) -> bool {
    environment.map_or(setting == Some("on"), |value| value == "1")
}

/// Resolves physical monitor dimensions for `match_monitor` startup, keeping
/// `Console::SeriesS` capped at `2560x1440` even on 4K monitors
/// unless the user explicitly overrides `VELO_RESOLUTION` / `display.resolution`.
fn resolve_match_monitor(w: u32, number: u32, series_s: bool) -> (u32, u32) {
    let clamped = monitor::clamp_match_monitor(w, number, series_s);
    if series_s && (clamped.0 > 2560 || clamped.1 > 1440) {
        (2560, 1440)
    } else {
        clamped
    }
}

fn install_pause_after_dispatcher(
    dispatcher: Result<(), &'static str>,
    install_pause: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    dispatcher.and_then(|()| install_pause())
}

#[cfg(test)]
#[test]
fn pause_hooks_are_not_installed_without_the_dispatcher() {
    assert_eq!(
        install_pause_after_dispatcher(Err("slot write failed"), || panic!("pause hooks ran")),
        Err("slot write failed"),
    );
    assert_eq!(install_pause_after_dispatcher(Ok(()), || Ok(())), Ok(()));
}

#[cfg(test)]
mod pipeline_residency_tests {
    use super::keep_graphics_pipelines;
    use std::ffi::OsStr;

    #[test]
    fn residency_is_opt_in_and_environment_overrides_the_settings_file() {
        assert!(!keep_graphics_pipelines(None, None));
        assert!(!keep_graphics_pipelines(None, Some("default")));
        assert!(!keep_graphics_pipelines(None, Some("off")));
        assert!(keep_graphics_pipelines(None, Some("on")));
        assert!(keep_graphics_pipelines(Some(OsStr::new("1")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0")), Some("on")));
        assert!(!keep_graphics_pipelines(
            Some(OsStr::new("invalid")),
            Some("on")
        ));
    }
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `velo_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(picture: &LoadedImage, digest: &str) -> Result<()> {
    use velo_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        (
            "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@",
            bvh::build as *const () as usize,
        ),
        (
            "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@",
            bvh::rehydrate as *const () as usize,
        ),
        (
            "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@",
            bvh::copy as *const () as usize,
        ),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| {
        picture
            .bound_import(DLL, symbol)
            .is_some_and(|(_, location)| location != 0)
    };
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!(
            "hook: none for the ray-tracing structure builder: no bound import {missing}"
        );
        return Ok(());
    }
    if !hooks::bvh_memory(digest, picture.base()) {
        tracing::warn!(
            "hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured"
        );
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, record) in imports {
        let initial = picture.hook_import(DLL, symbol, record)?;
        if symbol == PREBUILD {
            console_prebuild = initial.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

/// Unless `VELO_UPSCALER=off` (or `0`): the title's FidelityFX upscaler is answered
/// by DLSS, FSR or DittoSR (`velo_gpu::dlss`, `velo_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX, AMD's runtime and DittoSR's on the host device);
/// each one missing is said, and with none the title is left as it is.
fn dlss(digest: &str, picture: &LoadedImage) -> Result<()> {
    use velo_hle::dlss;
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let chosen_mode = velo_game::hooks::hooks(digest).and_then(|value| value.upscaler_mode);
    if !dlss::wanted() {
        if let Some(chosen_mode) = chosen_mode {
            hooks::upscaler_mode_pick_only(picture.base(), &chosen_mode);
        }
        return Ok(());
    }
    let not_used = |reason: &str| {
        println!("dlss           not used: {reason}");
        dlss::not_used(reason);
        if let Some(chosen_mode) = chosen_mode {
            hooks::upscaler_mode_pick_only(picture.base(), &chosen_mode);
        }
    };
    let Some(chosen_mode) = chosen_mode else {
        println!("dlss           not used: no hooks for this build (the upscaler's pick)");
        dlss::not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        (
            "ffxCreateContext",
            dlss::create_context as *const () as usize,
        ),
        (
            "ffxDestroyContext",
            dlss::destroy_context as *const () as usize,
        ),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports
        .iter()
        .find(|(symbol, _)| picture.bound_import(DLL, symbol).is_none())
    {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let mut ready = false;
    let (amd, ditto) = (Library::Amd, Library::Ditto);
    for (upscaler, name, prepared) in [
        (dlss::DLSS, "DLSS", dlss::prepare()),
        (dlss::FSR, "FSR", fsr::prepare(amd)),
        (dlss::DITTO, "DittoSR", fsr::prepare(ditto)),
        (dlss::XESS, "XeSS", xess::prepare()),
    ] {
        match prepared {
            Ok(text_line) => {
                println!("dlss           {name}: {text_line}");
                ready = true;
            }
            Err(reason) => {
                println!("dlss           {name} not there: {reason}");
                dlss::missing(upscaler, &reason);
                if upscaler == dlss::DLSS {
                    dlss::missing(dlss::DLSS_RR, &reason);
                }
            }
        }
    }
    if !ready {
        not_used("neither DLSS, FSR nor DittoSR is there");
        return Ok(());
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, record) in imports {
        picture.hook_import(DLL, symbol, record)?;
        tracing::debug!("hook: {symbol} (VELO_UPSCALER)");
    }
    if hooks::upscaler_mode(picture.base(), &chosen_mode) {
        // Frame generation goes by the upscaler dispatch's inputs.
        hooks::camera_source(digest, picture.base());
        // Each generator's answer: NGX's where DLSS's prepare made it
        // ready, AMD's where its runtime loads (`velo_hle::ffx::prepare`).
        for text_line in velo_hle::dlssfg::prepare() {
            println!("dlss           {text_line}");
        }
    }
    Ok(())
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    velo_loader::dump_stacks_on_schedule();
    velo_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &velo_hle::HostPolicy, library: &str) -> bool {
    !host.allows(library) && !velo_hle::registry().iter().any(|item| item.serves(library))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: velo_hle::HostPolicy,
    title_dir: PathBuf,
    cache_dir: PathBuf,
    policy: velo_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: Mutex<Vec<(String, LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, velo_loader::BindReport),
    ) -> Result<Option<usize>> {
        use velo_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let updated = {
                let mut mapped = self
                    .mapped
                    .lock()
                    .unwrap_or_else(|this_error| this_error.into_inner());
                let desired = |library: &str| {
                    title_dll(&self.host, library) && image_named(library).is_none()
                };
                let updated =
                    velo_loader::load_title_dll(file, &self.title_dir, &self.cache_dir, &desired)?;
                let hle = velo_hle::HleResolver::new(self.host.clone());
                let with_title_dlls = velo_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = velo_loader::WithTitleDlls {
                    inner: &with_title_dlls,
                    dlls: &updated,
                };
                // As at startup: Bink imports of DLLs loaded later too.
                let resolver = SkipMovies { inner: &resolver };
                for (name, library) in &updated {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        library.base()
                    );
                    show(name, library.bind_imports(&resolver, self.policy)?);
                    set_image_path(library.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(updated.iter().cloned());
                updated
            };
            let failed = updated
                .iter()
                .enumerate()
                .find_map(|(index, (name, library))| {
                    // SAFETY: bound above, dependencies attached first.
                    let attached = unsafe { library.attach() };
                    attached
                        .err()
                        .map(|item| (index, item.context(format!("attaching {name}"))))
                });
            let Some((i, error)) = failed else {
                return Ok(updated.last().map(|(_, library)| library.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = updated.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|this_error| this_error.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, finished) in updated[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { finished.detach() };
            }
            for (_, library) in updated {
                forget_image(library.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { library.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[derive(Default)]
struct LoaderLock {
    owner: Mutex<(Option<ThreadId>, usize)>,
    free: Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, callback: impl FnOnce() -> T) -> T {
        let me = thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|error| error.into_inner());
        {
            let mut holder = lock();
            while holder.0.is_some_and(|value| value != me) {
                holder = self
                    .free
                    .wait(holder)
                    .unwrap_or_else(|error| error.into_inner());
            }
            *holder = (Some(me), holder.1 + 1);
        }
        let result = callback();
        let mut holder = lock();
        holder.1 -= 1;
        if holder.1 == 0 {
            holder.0 = None;
            self.free.notify_one();
        }
        result
    }
}

/// The prompt style `VELO_PROMPTS=auto` picks, once at start: key caps when
/// mouse & keyboard is asked for (`VELO_CONTROLS=mnk`) or no controller is
/// connected, PlayStation symbols for a DualSense/DS4, else the stock Xbox
/// prompts (`None`).
fn auto_prompt_style() -> Option<velo_game::prompts::Style> {
    use velo_hle::modules::gameinput::{self, mouse::ControlsMode};
    let mode = gameinput::mouse::controls_mode();
    let style = pick_prompt_style(
        mode,
        gameinput::playstation_pad_present,
        gameinput::xinput_pad_present,
    );
    tracing::info!(
        controls = match mode {
            ControlsMode::Mnk => "mnk",
            ControlsMode::Pad => "pad",
            ControlsMode::Auto => "auto",
        },
        style = match style {
            Some(velo_game::prompts::Style::KeyCaps) => "key caps",
            Some(velo_game::prompts::Style::PlayStation) => "PlayStation",
            Some(velo_game::prompts::Style::Steam) => "Steam",
            None => "Xbox",
        },
        "prompts: VELO_PROMPTS=auto picked the button style"
    );
    style
}

/// [`auto_prompt_style`]'s choice; the pad checks are asked only when needed
/// (an empty XInput slot is slow to answer).
fn pick_prompt_style(
    chosen_mode: velo_hle::modules::gameinput::mouse::ControlsMode,
    playstation_padding: impl FnOnce() -> bool,
    xinput_padding: impl FnOnce() -> bool,
) -> Option<velo_game::prompts::Style> {
    use velo_game::prompts::Style;
    use velo_hle::modules::gameinput::mouse::ControlsMode;
    if chosen_mode == ControlsMode::Mnk {
        Some(Style::KeyCaps)
    } else if playstation_padding() {
        Some(Style::PlayStation)
    } else if chosen_mode == ControlsMode::Pad || xinput_padding() {
        None
    } else {
        Some(Style::KeyCaps)
    }
}

#[cfg(test)]
mod prompt_style_tests {
    use super::pick_prompt_style;
    use velo_game::prompts::Style;
    use velo_hle::modules::gameinput::mouse::ControlsMode;

    #[test]
    fn mouse_and_keyboard_asked_for_shows_key_caps_even_with_pads() {
        assert_eq!(
            pick_prompt_style(ControlsMode::Mnk, || true, || true),
            Some(Style::KeyCaps)
        );
    }

    #[test]
    fn playstation_pad_shows_playstation_symbols() {
        assert_eq!(
            pick_prompt_style(ControlsMode::Auto, || true, || false),
            Some(Style::PlayStation)
        );
        assert_eq!(
            pick_prompt_style(ControlsMode::Pad, || true, || false),
            Some(Style::PlayStation)
        );
    }

    #[test]
    fn xbox_pad_or_pad_mode_keeps_xbox_prompts() {
        assert_eq!(
            pick_prompt_style(ControlsMode::Auto, || false, || true),
            None
        );
        assert_eq!(
            pick_prompt_style(ControlsMode::Pad, || false, || false),
            None
        );
    }

    #[test]
    fn no_controller_shows_key_caps() {
        assert_eq!(
            pick_prompt_style(ControlsMode::Auto, || false, || false),
            Some(Style::KeyCaps)
        );
    }

    #[test]
    fn mnk_never_asks_about_pads() {
        let style = pick_prompt_style(
            ControlsMode::Mnk,
            || panic!("PlayStation check asked"),
            || panic!("XInput check asked"),
        );
        assert_eq!(style, Some(Style::KeyCaps));
    }
}

pub(crate) const MENU_VARS: [(&str, &str, fn(&str) -> Option<&'static str>); 17] = [
    ("controls", "VELO_CONTROLS", |v| match v {
        "mnk" => Some("mnk"),
        "pad" => Some("pad"),
        _ => None,
    }),
    ("prompts", "VELO_PROMPTS", |v| match v {
        "xbox" => Some("xbox"),
        "playstation" => Some("playstation"),
        "keys" => Some("keys"),
        "steam" => Some("steam"),
        _ => None,
    }),
    ("ds_triggers", "VELO_DS_TRIGGERS", |v| match v {
        "0" => Some("0"),
        "1" => Some("1"),
        _ => None,
    }),
    ("mfg_unlocker", "VELO_MFG_UNLOCKER", |v| match v {
        "1" => Some("1"),
        "0" => Some("0"),
        _ => None,
    }),
    ("fg_camera", "VELO_FG_CAMERA", |v| match v {
        "projection" => Some("projection"),
        "synced" => Some("synced"),
        "real" => Some("real"),
        _ => None,
    }),
    ("fg_backend", "VELO_FG_BACKEND", |v| {
        (v == "streamline").then_some("streamline")
    }),
    ("perf_overlay", "VELO_PERF_OVERLAY", |v| match v {
        "mini" => Some("mini"),
        "1" | "medium" => Some("medium"),
        _ => None,
    }),
    ("advisor", "VELO_NO_ADVISOR", |v| (v == "0").then_some("1")),
    ("stretch", "VELO_STRETCH", |v| (v == "1").then_some("1")),
    ("display_mode", "VELO_DISPLAY_MODE", |v| match v {
        "borderless" => Some("borderless"),
        "fullscreen" => Some("fullscreen"),
        "windowed" => Some("windowed"),
        _ => None,
    }),
    (
        "perf_overlay_style",
        "VELO_PERF_OVERLAY_STYLE",
        |v| match v {
            "classic" | "v063" | "v0.6.3" | "legacy" => Some("classic"),
            "modern" => Some("modern"),
            _ => None,
        },
    ),
    ("panel_corner", "VELO_PANEL_CORNER", |v| match v {
        "top-left" | "top_left" => Some("top-left"),
        "top-center" | "top_center" => Some("top-center"),
        "top-right" | "top_right" => Some("top-right"),
        "bottom-left" | "bottom_left" => Some("bottom-left"),
        "bottom-right" | "bottom_right" => Some("bottom-right"),
        _ => None,
    }),
    ("shader_toast", "VELO_SHADER_TOAST", |v| match v {
        "0" | "off" | "false" => Some("0"),
        "1" | "on" | "true" => Some("1"),
        _ => None,
    }),
    ("panel_opacity", "VELO_PANEL_OPACITY", |v| match v {
        "0" => Some("0"),
        "25" => Some("25"),
        "75" => Some("75"),
        "100" => Some("100"),
        _ => None,
    }),
    ("panel_small_detail", "VELO_PANEL_SMALL_DETAIL", |v| {
        (v == "0").then_some("0")
    }),
    ("panel_scale", "VELO_PANEL_SCALE", |v| match v {
        "50" => Some("50"),
        "60" => Some("60"),
        "70" => Some("70"),
        "80" => Some("80"),
        "90" => Some("90"),
        "110" => Some("110"),
        "120" => Some("120"),
        "130" => Some("130"),
        "140" => Some("140"),
        "150" => Some("150"),
        _ => None,
    }),
    ("panel_color", "VELO_PANEL_COLOR", |v| match v {
        "plum" => Some("plum"),
        "graphite" => Some("graphite"),
        "navy" => Some("navy"),
        "petrol" => Some("petrol"),
        "forest" => Some("forest"),
        "wine" => Some("wine"),
        "violet" => Some("violet"),
        "brown" => Some("brown"),
        "midnight" => Some("midnight"),
        _ => None,
    }),
];

fn saved_switch(value: &str) -> Option<&'static str> {
    match value {
        "0" => Some("0"),
        "1" => Some("1"),
        _ => None,
    }
}

const SHEET_VARS: [(&str, &str, fn(&str) -> Option<&'static str>); 9] = [
    ("vsync", "VELO_VSYNC", saved_switch),
    ("vignette", "VELO_VIGNETTE", saved_switch),
    ("ds_haptics", "VELO_DS_HAPTICS", saved_switch),
    ("rt_gi_ultra", "VELO_RT_GI_ULTRA", saved_switch),
    ("hdr", "VELO_HDR", |v| (v == "1").then_some("1")),
    ("rt_ultra", "VELO_RT_ULTRA", |v| match v {
        "crisp" => Some("crisp"),
        "max" => Some("max"),
        "auto" => Some("auto"),
        _ => None,
    }),
    ("dlss_preset", "VELO_DLSS_PRESET", |v| {
        velo_hle::settings::velo_config::dlss_preset_choice(v).filter(|item| !item.is_empty())
    }),
    ("frame_warp", "VELO_FRAME_WARP", |v| {
        (v == "on").then_some("on")
    }),
    ("dlss_nr", "VELO_DLSS_NR", |v| (v == "1").then_some("1")),
];

/// The start options chosen in the settings menu (its own file beside the
/// title's settings file, `velo_hle::settings`): each variable the
/// environment does not set is set from it, each budget the command line
/// does not give is taken from it. Run before startup probes, mods and the title.
const PIPELINE_VARS: [&str; 15] = [
    "VELO_UPSCALER",
    "VELO_DLSS_RR",
    "VELO_RR_RAW",
    "VELO_RR_RAW_TITLE",
    "VELO_FG_BACKEND",
    "VELO_FRAME_GENERATOR",
    "VELO_XESS_FG",
    "VELO_FRAME_GENERATION",
    "VELO_MFG_UNLOCKER",
    "VELO_REFLEX",
    "VELO_FRAME_WARP",
    "VELO_FRAME_WARP_WITH_FG",
    "VELO_DLSS_NR",
    "VELO_DLSS_NR_BUILD",
    "VELO_HDR",
];

fn claim_and_migrate(velo_path: &Path) {
    use velo_hle::settings::boot;
    match boot::acquire_lock(velo_path) {
        Ok(boot::Claim::HeldBy(pid)) => {
            println!(
                "settings       {} is in use by velo process {pid}; this session reads it but will not save changes",
                velo_path.display()
            );
            return;
        }
        Ok(boot::Claim::Owned) => {}
        Err(e) => tracing::warn!(
            "settings: {} not created ({e})",
            boot::lock_path(velo_path).display()
        ),
    }
    match boot::migrate_file(velo_path) {
        Ok(Some(summary)) => println!(
            "settings       {} moved to the shared layout ({} keys moved, {} duplicates dropped); the original is {}",
            velo_path.display(),
            summary.moved_keys.len(),
            summary.removed_duplicates.len(),
            boot::backup_path(velo_path).display()
        ),
        Ok(None) => {}
        Err(e) => tracing::warn!("settings: {} not migrated ({e})", velo_path.display()),
    }
}

fn enforce_pipeline_flag(contents: Option<&str>) -> bool {
    contents.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )
    })
}

fn should_enforce_pipeline(bench: bool, enforce_flag: Option<&str>) -> bool {
    !bench || enforce_pipeline_flag(enforce_flag)
}

fn apply_pipeline(
    document: &VeloDocument,
    overridden: BTreeSet<String>,
    bench: bool,
    enforce_pipeline: bool,
    probe_capabilities: impl FnOnce(&Path) -> velo_hle::settings::boot::SystemCaps,
) {
    use velo_hle::settings::boot;
    let executable_folder = env::current_exe()
        .ok()
        .and_then(|executable| executable.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let capabilities = probe_capabilities(&executable_folder);
    let canonical = document.canonical_doc();
    let (_, effective) = boot::resolve(&canonical, capabilities, overridden.clone());
    let receipt = effective.format_boot_receipt();
    tracing::info!("{receipt}");
    for text_line in receipt.lines() {
        println!("settings       {text_line}");
    }
    audit::arm(bench);
    if bench && !enforce_pipeline {
        return;
    }
    let nr_override = boot::nr_override_dir();
    let environment = boot::pipeline_env(&effective, &executable_folder, nr_override.as_deref());
    for (variable, value) in environment
        .into_iter()
        .chain(boot::beer_rr_env(&canonical, &effective))
    {
        if overridden.contains(variable) {
            continue;
        }
        unsafe { env::set_var(variable, &value) };
        velo_hle::settings::set_by_menu(variable);
        boot::note_pipeline_var(variable);
        println!("settings       pipeline: {variable}={value}");
    }
}

pub fn menu_choices(
    executable: &Path,
    stream: Option<u64>,
    card: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    menu_choices_with_probe(
        executable,
        stream,
        card,
        velo_hle::settings::boot::probe_caps,
    )
}

fn menu_choices_with_probe(
    executable: &Path,
    stream: Option<u64>,
    card: Option<u64>,
    probe_capabilities: impl FnOnce(&Path) -> velo_hle::settings::boot::SystemCaps,
) -> (Option<u64>, Option<u64>) {
    let bench = ingame::bench_mode(env::vars());
    if let Some(velo_path) = velo_hle::settings::velo_config::active_path() {
        let inherited: BTreeSet<String> = PIPELINE_VARS
            .iter()
            .filter(|variable| env::var_os(variable).is_some())
            .map(|variable| (*variable).to_owned())
            .collect();
        claim_and_migrate(&velo_path);
        let document = match VeloDocument::load_file(&velo_path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => VeloDocument::new(),
            Err(e) => {
                tracing::warn!("settings: {} not read ({e})", velo_path.display());
                VeloDocument::new()
            }
        };
        let mut ach_config = velo_hle::settings::velo_config::read_achievements_config(&document);
        if achievements::apply_env_override(
            &mut ach_config,
            env::var("VELO_ACHIEVEMENTS").ok().as_deref(),
        ) {
            velo_hle::settings::record_override("VELO_ACHIEVEMENTS");
            println!(
                "settings       override: VELO_ACHIEVEMENTS={}",
                u8::from(ach_config.enabled)
            );
        }
        achievements::set_config(ach_config);
        let enforce_pipeline =
            enforce_pipeline_flag(env::var("VELO_ENFORCE_PIPELINE").ok().as_deref());
        let chosen_plan = velo_hle::settings::velo_config::build_startup_plan(
            &document,
            bench && !enforce_pipeline,
        );
        // The launcher can already have exported an explicit override. Preserve
        // its ownership when the environment resolver correctly skips a duplicate.
        for (lookup_key, value) in &chosen_plan.overrides {
            if value
                .as_ref()
                .is_some_and(|this_value| env::var(lookup_key).as_ref() == Ok(this_value))
            {
                velo_hle::settings::record_override(lookup_key);
            }
        }
        let mut applied_velo_variables: Vec<String> = Vec::new();
        for change in chosen_plan.resolve(|variable| env::var_os(variable).is_some()) {
            match change {
                StartupEnv::Unset(this_unset) => {
                    velo_hle::settings::record_override(&this_unset);
                    // SAFETY: single-threaded startup before worker threads spawn.
                    unsafe { env::remove_var(&this_unset) };
                    println!("settings       override: unset {this_unset}");
                }
                StartupEnv::Override(k, val) => {
                    velo_hle::settings::record_override(&k);
                    // SAFETY: single-threaded startup before worker threads spawn.
                    unsafe { env::set_var(&k, &val) };
                    println!("settings       override: {k}={val}");
                    applied_velo_variables.push(k);
                }
                StartupEnv::Menu(variable, val) => {
                    // SAFETY: single-threaded startup before worker threads spawn.
                    unsafe { env::set_var(variable, &val) };
                    velo_hle::settings::set_by_menu(variable);
                    applied_velo_variables.push(variable.to_owned());
                    println!("settings       velo.toml: {variable}={val}");
                }
            }
        }
        if !applied_velo_variables.is_empty() {
            bug_bundle::note_velo_vars(applied_velo_variables);
        }
        if chosen_plan.heatwave_off && !chosen_plan.clears("VELO_SKIP_PIPELINES") {
            let existing = env::var("VELO_SKIP_PIPELINES").ok();
            let merged = velo_hle::settings::velo_config::append_skip_pipelines(
                existing.as_deref(),
                HEATWAVE_SKIP_HASHES,
            );
            // SAFETY: single-threaded startup before worker threads spawn.
            unsafe { env::set_var("VELO_SKIP_PIPELINES", &merged) };
            if existing.is_none() {
                velo_hle::settings::set_by_menu("VELO_SKIP_PIPELINES");
            }
            println!("settings       velo.toml: VELO_SKIP_PIPELINES={merged}");
        }
        let mut overridden = inherited;
        overridden.extend(
            chosen_plan
                .overrides
                .iter()
                .map(|(lookup_key, _)| lookup_key.clone()),
        );
        apply_pipeline(
            &document,
            overridden,
            bench,
            enforce_pipeline,
            probe_capabilities,
        );
        velo_hle::settings::prime_frame_generation();
        return (
            stream.or(chosen_plan.stream_budget_mb),
            card.or(chosen_plan.card_budget_mb),
        );
    }

    let mut ach_config = AchievementsConfig::default();
    if achievements::apply_env_override(
        &mut ach_config,
        env::var("VELO_ACHIEVEMENTS").ok().as_deref(),
    ) {
        velo_hle::settings::record_override("VELO_ACHIEVEMENTS");
        achievements::set_config(ach_config);
        println!(
            "settings       override: VELO_ACHIEVEMENTS={}",
            u8::from(ach_config.enabled)
        );
    }

    let Ok(config) = Config::load() else {
        return (stream, card);
    };
    let title_folder = executable.parent().unwrap_or(Path::new("."));
    let manifest =
        fs::read_to_string(title_folder.join("MicrosoftGame.config")).unwrap_or_default();
    let title = Title::from_manifest(&manifest);
    let Ok(storage) = config.data_subdir(&format!("{:08X}/storage", title.id)) else {
        return (stream, card);
    };
    let settings = storage.with_file_name("settings.ini");
    let value = |lookup_key: &str| velo_hle::settings::menu_value(&settings, lookup_key);
    for (lookup_key, variable, destination) in MENU_VARS.into_iter().chain(SHEET_VARS) {
        if !menu_sets(lookup_key, env::var_os(variable).is_some(), bench) {
            continue;
        }
        if let Some(destination) = value(lookup_key).as_deref().and_then(destination) {
            // SAFETY: at the start, before any thread of ours reads the environment.
            unsafe { env::set_var(variable, destination) };
            velo_hle::settings::set_by_menu(variable);
            println!("settings       menu: {variable}={destination}");
        }
    }
    if value("fg_backend").as_deref() == Some("mvfg")
        && env::var_os("VELO_FG_BACKEND").is_none()
        && env::var_os("VELO_FRAME_GENERATOR").is_none()
    {
        // SAFETY: single-threaded startup before worker threads spawn.
        unsafe { env::set_var("VELO_FRAME_GENERATOR", "mvfg") };
        velo_hle::settings::set_by_menu("VELO_FRAME_GENERATOR");
        velo_hle::settings::boot::note_pipeline_var("VELO_FRAME_GENERATOR");
    }
    if env::var("VELO_FRAME_GENERATOR").as_deref() == Ok("mvfg") {
        if env::var_os("VELO_FG_BACKEND").is_none() {
            // SAFETY: single-threaded startup before worker threads spawn.
            unsafe { env::set_var("VELO_FG_BACKEND", "mvfg") };
            velo_hle::settings::set_by_menu("VELO_FG_BACKEND");
        }
        if env::var_os("VELO_FRAME_GENERATION").is_none()
            && let Some(multiplier) = value("frame_generation")
            && matches!(
                multiplier.as_str(),
                "off" | "2x" | "3x" | "4x" | "5x" | "6x"
            )
        {
            // SAFETY: single-threaded startup before worker threads spawn.
            unsafe { env::set_var("VELO_FRAME_GENERATION", &multiplier) };
            velo_hle::settings::set_by_menu("VELO_FRAME_GENERATION");
        }
        velo_hle::settings::prime_frame_generation();
    }
    let allowance = |lookup_key: &str| {
        value(lookup_key).and_then(|this_value| parse_budget_mb(&this_value).ok())
    };
    (
        stream.or_else(|| allowance("stream_budget")),
        card.or_else(|| allowance("card_budget")),
    )
}

fn menu_sets(key: &str, in_environment: bool, bench: bool) -> bool {
    !in_environment
        && !(bench
            && matches!(
                key,
                "perf_overlay"
                    | "hdr"
                    | "rt_ultra"
                    | "dlss_preset"
                    | "frame_warp"
                    | "dlss_nr"
                    | "vsync"
                    | "vignette"
                    | "ds_haptics"
                    | "rt_gi_ultra"
            ))
}

#[cfg(test)]
mod output_tests {
    use super::{is_native_ultrawide, should_auto_enable_virtual_hud, should_enforce_pipeline};

    #[test]
    fn bench_skips_pipeline_env_unless_velo_enforce_pipeline_is_set() {
        assert!(should_enforce_pipeline(false, None));
        assert!(!should_enforce_pipeline(true, None));
        assert!(!should_enforce_pipeline(true, Some("0")));
        assert!(!should_enforce_pipeline(true, Some("off")));
        assert!(should_enforce_pipeline(true, Some("1")));
        assert!(should_enforce_pipeline(true, Some("true")));
    }

    #[test]
    fn native_ultrawide_output_routing() {
        for size in [
            (1920, 1200),
            (2560, 1080),
            (2560, 1600),
            (3440, 1440),
            (3840, 1600),
            (5120, 1440),
            (5120, 2160),
        ] {
            assert!(is_native_ultrawide(size), "{size:?}");
        }
        for size in [(3840, 2160), (2560, 1440), (1920, 1080)] {
            assert!(!is_native_ultrawide(size), "{size:?}");
        }
    }

    #[test]
    fn taller_16_10_auto_enables_virtual_hud_on_supported_series_x() {
        let retail = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
        for resource in [(2560, 1600), (1920, 1200)] {
            assert!(
                should_auto_enable_virtual_hud(resource, false, retail),
                "{resource:?}"
            );
            assert!(
                !should_auto_enable_virtual_hud(resource, true, retail),
                "{resource:?}"
            );
            assert!(
                !should_auto_enable_virtual_hud(resource, false, "other"),
                "{resource:?}"
            );
        }
        assert!(!should_auto_enable_virtual_hud((3440, 1440), false, retail));
        assert!(!should_auto_enable_virtual_hud((2560, 1440), false, retail));
    }
}

#[cfg(test)]
mod menu_choice_tests {
    use super::menu_sets;

    #[test]
    fn launcher_handoff_primes_fg_before_loading_title_settings() {
        use velo_hle::settings::{self, velo_config};
        const CHILD: &str = "VELO_TEST_VELO_HANDOFF";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "run::menu_choice_tests::launcher_handoff_primes_fg_before_loading_title_settings"])
                .env(CHILD, "1").env("VELO_REFLEX", "boost").status().unwrap();
            assert!(result.success());
            return;
        }
        let folder = std::env::temp_dir().join(format!("velo-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let config = folder.join("velo.toml");
        std::fs::write(&config, "[graphics]\nupscaler = 'fsr'\nframe_generation = '2x'\nframe_generator = 'dlss'\nstreamline = 'auto'\n[ui]\nperf_overlay = 'mini'\n[overrides]\nVELO_REFLEX = 'boost'\n").unwrap();
        let stale = folder.join("settings.ini");
        std::fs::write(&stale, "frame_generation = off\n").unwrap();
        velo_config::set_active_path(velo_config::resolve_active_path(Some(&config)));
        super::menu_choices(&folder.join("title.exe"), None, None);
        assert_eq!(velo_gpu::dlssfg::asked_count(), 1);
        assert!(
            std::env::var_os("VELO_FG_BACKEND").is_none(),
            "streamline=auto leaves VELO_FG_BACKEND unset for soft fallback"
        );
        assert_eq!(std::env::var("VELO_PERF_OVERLAY").as_deref(), Ok("mini"));
        settings::load(stale);
        assert_eq!(velo_gpu::dlssfg::asked_count(), 1);
    }

    #[test]
    fn mvfg_boot_keeps_the_native_generator_through_title_settings_load() {
        use settings::boot::{FgBackend, GpuVendor, NvidiaArch, SystemCaps};
        use velo_gpu::{dlssfg, mfg, slfg};
        use velo_hle::settings::{self, velo_config};

        const CHILD: &str = "VELO_TEST_MVFG_BOOT";
        let Ok(case) = std::env::var(CHILD) else {
            for case in ["canonical", "overrides", "backend_only"] {
                let mut child = std::process::Command::new(std::env::current_exe().unwrap());
                child
                    .args(["--exact", "run::menu_choice_tests::mvfg_boot_keeps_the_native_generator_through_title_settings_load"])
                    .env(CHILD, case);
                for variable in super::PIPELINE_VARS {
                    child.env_remove(variable);
                }
                assert!(child.status().unwrap().success(), "{case}");
            }
            return;
        };

        let (contents, total, backend) = match case.as_str() {
            "canonical" => (
                "[graphics]\nupscaler = \"dlss\"\nfg_backend = \"mvfg\"\nfg_multiplier = \"3x\"\n",
                2,
                "mvfg",
            ),
            "overrides" => (
                "[graphics]\nupscaler = \"dlss\"\n[overrides]\nVELO_FRAME_GENERATOR = \"mvfg\"\nVELO_FRAME_GENERATION = \"2x\"\nVELO_FG_BACKEND = \"off\"\n",
                1,
                "off",
            ),
            "backend_only" => (
                "[graphics]\nupscaler = \"dlss\"\n[overrides]\nVELO_FG_BACKEND = \"mvfg\"\nVELO_FRAME_GENERATION = \"2x\"\n",
                1,
                "mvfg",
            ),
            _ => panic!("unknown case {case}"),
        };
        let folder = std::env::temp_dir().join(format!("velo-mvfg-boot-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let config = folder.join("velo.toml");
        std::fs::write(&config, contents).unwrap();
        let stale = folder.join("settings.ini");
        std::fs::write(&stale, "frame_generation = off\nframe_generator = dlss\n").unwrap();
        velo_config::set_active_path(velo_config::resolve_active_path(Some(&config)));

        super::menu_choices_with_probe(&folder.join("title.exe"), None, None, |_| SystemCaps {
            gpu_vendor: GpuVendor::Nvidia,
            nvidia_arch: NvidiaArch::Ada40,
            hags_enabled: true,
            has_mfg_unlocker_dll: true,
            has_streamline_dll: true,
            has_dlssg_dll: true,
            ..SystemCaps::default()
        });

        assert_eq!(
            settings::boot::boot_effective().unwrap().fg_backend,
            FgBackend::Mvfg
        );
        assert_eq!(std::env::var("VELO_FRAME_GENERATOR").as_deref(), Ok("mvfg"));
        assert_eq!(std::env::var("VELO_FG_BACKEND").as_deref(), Ok(backend));
        assert_eq!(dlssfg::chosen(), dlssfg::Generator::Mvfg);
        assert_eq!(dlssfg::asked_count(), total);

        settings::load(stale);
        mfg::set_external_loaded(true);
        assert!(!slfg::backend_streamline());
        assert!(!dlssfg::dlss_generator_selected());
        assert_eq!(dlssfg::chosen(), dlssfg::Generator::Mvfg);
        assert_eq!(dlssfg::asked_count(), total);
        settings::boot::release_lock();
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_mfg_unlocker_menu_choice_passes_only_an_explicit_on_or_off() {
        let (_, variable, destination) = super::MENU_VARS
            .into_iter()
            .find(|(lookup_key, ..)| *lookup_key == "mfg_unlocker")
            .unwrap();
        assert_eq!(variable, "VELO_MFG_UNLOCKER");
        assert_eq!(destination("1"), Some("1"));
        assert_eq!(destination("0"), Some("0"));
        for auto in ["auto", "", "on", "off", "2"] {
            assert_eq!(destination(auto), None, "{auto}");
        }
    }

    #[test]
    fn saved_native_window_prompt_and_switch_choices_reach_startup_without_toml() {
        for (lookup_key, values) in [
            (
                "display_mode",
                &["borderless", "fullscreen", "windowed"][..],
            ),
            ("prompts", &["steam", "keys", "xbox", "playstation"]),
            ("vsync", &["0", "1"]),
            ("ds_haptics", &["0", "1"]),
            ("rt_gi_ultra", &["0", "1"]),
            ("vignette", &["0", "1"]),
        ] {
            let (_, _, decode) = super::MENU_VARS
                .into_iter()
                .chain(super::SHEET_VARS)
                .find(|(name, ..)| *name == lookup_key)
                .unwrap();
            for &value in values {
                assert_eq!(decode(value), Some(value), "{lookup_key}");
            }
        }
    }

    #[test]
    fn the_dlss_preset_menu_choice_passes_only_explicit_presets() {
        let (_, variable, destination) = super::SHEET_VARS
            .into_iter()
            .find(|(lookup_key, ..)| *lookup_key == "dlss_preset")
            .unwrap();
        assert_eq!(variable, "VELO_DLSS_PRESET");
        for preset in ["j", "k", "l", "m"] {
            assert_eq!(destination(preset), Some(preset));
        }
        assert_eq!(destination(" K "), Some("k"));
        assert_eq!(destination("13"), Some("m"));
        for unset in ["", "default", "auto", "0", "e"] {
            assert_eq!(destination(unset), None, "{unset}");
        }
    }

    #[test]
    fn a_bench_run_keeps_its_own_hud_and_never_takes_the_saved_one() {
        assert!(menu_sets("perf_overlay", false, false));
        assert!(
            !menu_sets("perf_overlay", false, true),
            "a saved size never reaches a bench run"
        );
        assert!(
            !menu_sets("perf_overlay", true, true),
            "an explicit VELO_PERF_OVERLAY stays as the recipe set it"
        );
        assert!(!menu_sets("perf_overlay", true, false));
        for lookup_key in ["hdr", "rt_ultra", "dlss_preset", "frame_warp", "dlss_nr"] {
            assert!(menu_sets(lookup_key, false, false));
            assert!(!menu_sets(lookup_key, false, true));
            assert!(!menu_sets(lookup_key, true, true));
        }
        assert!(menu_sets("fg_backend", false, true));
    }
}
/// `VELO_TITLE_WATCHDOG=0`: the title's watchdog is told to quit. It ends
/// the process when its heartbeat has not changed for 30 one-second ticks,
/// by writing to address 0 (`+0x23cf683`, which reads as a crash); velo
/// feeds the heartbeat while a draw waits for its pipeline, but a stall
/// elsewhere (stream-in, a long driver call) still trips it. In
/// previous runs on an RTX 5060 Laptop that ended at
/// `+0x23cf683` had stood 30 s with its frames stopped first. The flag is
/// set again every half second, as the title may clear it while it starts.
/// Off by default: with it a real hang stays a hang instead of ending.
struct QuietTitleWatchdog {
    stop: std::sync::Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for QuietTitleWatchdog {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker_thread) = self.worker.take() {
            worker_thread.thread().unpark();
            let _ = worker_thread.join();
        }
    }
}

fn quiet_title_watchdog(base: usize, digest: &blake3::Hash) -> Option<QuietTitleWatchdog> {
    if !env::var("VELO_TITLE_WATCHDOG").is_ok_and(|value| value.trim() == "0") {
        return None;
    }
    let Some(flag) = velo_loader::watchdog_quit_flag(base, digest) else {
        eprintln!(
            "VELO_TITLE_WATCHDOG=0: the title's watchdog is not where it is in 1.0.2.1; left alone"
        );
        return None;
    };
    eprintln!("VELO_TITLE_WATCHDOG=0: the title's 30 s watchdog is told to quit");
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let worker_stop = std::sync::Arc::clone(&stop);
    let worker_thread = Builder::new()
        .name("velo-watchdog-off".to_owned())
        .spawn(move || {
            // SAFETY: `QuietTitleWatchdog::drop` joins this thread before the mapped image is dropped.
            let byte = unsafe { &*(flag as *const AtomicU8) };
            while !worker_stop.load(Ordering::Acquire) {
                byte.fetch_or(1, Ordering::SeqCst);
                thread::park_timeout(Duration::from_millis(500));
            }
        });
    match worker_thread {
        Ok(worker_thread) => Some(QuietTitleWatchdog {
            stop,
            worker: Some(worker_thread),
        }),
        Err(error) => {
            eprintln!(
                "VELO_TITLE_WATCHDOG=0: the title's watchdog could not be told to quit: {error}"
            );
            None
        }
    }
}

#[cfg(test)]
mod v070_ux_tests {
    use super::{SHEET_VARS, is_native_ultrawide, resolve_match_monitor};

    #[test]
    fn match_monitor_keeps_series_s_capped_at_1440p_on_4k_and_1440p_monitors() {
        // Series S stays <= 2560x1440 under match_monitor (explicit VELO_RESOLUTION bypasses this helper).
        assert_eq!(resolve_match_monitor(3840, 2160, true), (2560, 1440));
        assert_eq!(resolve_match_monitor(2560, 1440, true), (2560, 1440));
        assert_eq!(resolve_match_monitor(3440, 1440, true), (2560, 1440));
        assert_eq!(resolve_match_monitor(2560, 1600, true), (2560, 1440));
        assert_eq!(resolve_match_monitor(1920, 1080, true), (1920, 1080));
        assert_eq!(resolve_match_monitor(1280, 800, true), (1280, 720));
        // Series X preserves native 16:9, ultrawide, and 16:10 (2560x1600 / 1920x1200) monitor resolutions.
        assert_eq!(resolve_match_monitor(3840, 2160, false), (3840, 2160));
        assert_eq!(resolve_match_monitor(2560, 1440, false), (2560, 1440));
        assert_eq!(resolve_match_monitor(3440, 1440, false), (3440, 1440));
        assert_eq!(resolve_match_monitor(2560, 1600, false), (2560, 1600));
        assert_eq!(resolve_match_monitor(1920, 1200, false), (1920, 1200));
        assert_eq!(resolve_match_monitor(2880, 1800, false), (2560, 1440));
    }

    #[test]
    fn ultrawide_and_dlss_preset_m_are_supported() {
        assert!(is_native_ultrawide((2560, 1080)));
        assert!(is_native_ultrawide((3440, 1440)));
        assert!(!is_native_ultrawide((2560, 1440)));

        let (_, _, normalize) = SHEET_VARS
            .iter()
            .find(|(lookup_key, _, _)| *lookup_key == "dlss_preset")
            .expect("dlss_preset in SHEET_VARS");
        assert_eq!(normalize("m"), Some("m"), "dlss_preset must allow preset M");
        assert_eq!(normalize("k"), Some("k"));
    }
}

#[cfg(test)]
mod patch_ownership {
    use velo_game::hooks;
    use velo_recomp::sync::{
        CRIT_SECTION_LOCK_RVA, MARK_STREAMING_RAW_RVA, MPMC_PRIORITY_POP_RVA, TARGET_RANGES,
    };
    use velo_recomp::tupdate::PATCH_RANGES;

    type Span = (usize, usize);

    fn recomp_spans(spans: &[(&'static str, usize, usize)]) -> Vec<Span> {
        spans
            .iter()
            .map(|&(_, begin, finish)| {
                assert!(finish > begin);
                (begin, finish - begin)
            })
            .collect()
    }
    const DESCRIPTOR: Span = (0x5df640, 5);
    const JOIN: Span = (0x5098940, 5);
    const END: Span = (0x5098990, 7);
    const FUTEX: [Span; 2] = [(0x4da4240, 16), (0x221c3b9, 9)];
    const PHASE: Span = (0x43c4370, 16);

    #[derive(Clone, Copy, Debug)]
    struct Write {
        owner: &'static str,
        start: usize,
        end: usize,
    }

    impl Write {
        fn new(holder: &'static str, (begin, length): Span) -> Self {
            assert_ne!(length, 0);
            Self {
                owner: holder,
                start: begin,
                end: begin.checked_add(length).unwrap(),
            }
        }

        fn overlaps(self, another: Self) -> bool {
            self.start < another.end && another.start < self.end
        }
    }

    fn conflicts(writes: &[Write]) -> Vec<(Write, Write)> {
        let mut pairs = vec![];
        for (index, &write) in writes.iter().enumerate() {
            for &item in &writes[..index] {
                if write.overlaps(item) {
                    pairs.push((write, item));
                }
            }
        }
        pairs
    }

    fn host_sites() -> [Span; 3] {
        let hooks =
            hooks::hooks("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
                .unwrap();
        let this_spin_fixes = hooks.spin_fixes.unwrap();
        [
            this_spin_fixes.critical_lock,
            this_spin_fixes.mpmc_pop,
            this_spin_fixes.frameheap_alloc,
        ]
        .map(|item| (item.rva, item.entry.len()))
    }

    #[test]
    fn candidates_intersect_only_at_the_lock() {
        let trace = crate::tupdate_trace::patch_ranges().collect::<Vec<_>>();
        assert_eq!(trace.len(), 27);
        assert_eq!(
            &trace[22..],
            &[
                (0x221c315, 5),
                (0x221c34a, 5),
                (0x4da415c, 5),
                (0x50f6be1, 5),
                (0x5271933, 5)
            ]
        );
        assert_eq!(host_sites(), [(0x4b40, 12), (0x4d9da60, 8), (0x31e30, 16)]);
        assert_eq!(TARGET_RANGES.len(), 16);
        assert_eq!(PATCH_RANGES.len(), 3);
        let sync_spans = recomp_spans(TARGET_RANGES);
        let update_spans = recomp_spans(PATCH_RANGES);
        let mut everything = vec![];
        for (holder, sites) in [
            ("trace", trace.as_slice()),
            ("descriptor", &[DESCRIPTOR][..]),
            ("join", &[JOIN, END][..]),
            ("sysdep", &FUTEX[..]),
            ("phase", &[PHASE][..]),
            ("host", &host_sites()[..]),
            ("sync", sync_spans.as_slice()),
            ("update", update_spans.as_slice()),
        ] {
            everything.extend(sites.iter().map(|&site| Write::new(holder, site)));
        }
        let mut pairs = conflicts(&everything);
        pairs.sort_by_key(|pair| pair.0.start);
        assert_eq!(pairs.len(), 2, "{pairs:#x?}");
        assert_eq!(
            (
                pairs[0].0.owner,
                pairs[0].1.owner,
                pairs[0].0.start,
                pairs[0].1.start
            ),
            ("sync", "host", 0x4b40, 0x4b40)
        );
        assert_eq!(
            (
                pairs[1].0.owner,
                pairs[1].1.owner,
                pairs[1].0.start,
                pairs[1].1.start
            ),
            (
                "update",
                "sync",
                MARK_STREAMING_RAW_RVA,
                MARK_STREAMING_RAW_RVA
            )
        );
        assert!(!Write::new("a", (0, 5)).overlaps(Write::new("b", (5, 1))));
        assert!(Write::new("a", (0, 5)).overlaps(Write::new("b", (4, 2))));
    }

    #[test]
    fn resolved_writes_are_disjoint_for_every_owner_choice() {
        // A partial installation or a missing TLS index can only remove
        // writes from these maximal sets. The futex escape still patches
        // both wrappers. Report always needs the join end.
        let host = host_sites();
        let sync_spans = recomp_spans(TARGET_RANGES);
        let update_spans = recomp_spans(PATCH_RANGES);
        for flag_bits in 0u32..(1 << 15) {
            let enabled = |bit: u32| flag_bits & (1 << bit) != 0;
            let trace = enabled(0);
            let join_mode = (flag_bits >> 1) & 3;
            let lean = join_mode >= 2 && enabled(3);
            let descriptor = enabled(4);
            let descriptor_active = join_mode != 0 && enabled(5);
            let mut writes = vec![Write::new("phase", PHASE)];
            if trace {
                writes.extend(
                    crate::tupdate_trace::patch_ranges().map(|item| Write::new("trace", item)),
                );
            }
            if join_mode != 0 {
                writes.push(Write::new("join", JOIN));
                if !lean {
                    writes.push(Write::new("join end", END));
                }
            }
            if descriptor && descriptor_active {
                writes.push(Write::new("join descriptor", DESCRIPTOR));
            } else if descriptor && trace {
                writes.push(Write::new("trace descriptor", DESCRIPTOR));
            }
            if enabled(6) {
                writes.extend(FUTEX.map(|futex| Write::new("sysdep", futex)));
            }
            for (index, site) in host.into_iter().enumerate() {
                if enabled(7 + index as u32) {
                    writes.push(Write::new("host", site));
                }
            }
            let mut sync_owns_streaming_raw = false;
            if enabled(10) {
                for &(image_offset, length) in &sync_spans {
                    if (enabled(7) && image_offset == CRIT_SECTION_LOCK_RVA)
                        || (enabled(8) && image_offset == MPMC_PRIORITY_POP_RVA)
                    {
                        continue;
                    }
                    if image_offset == MARK_STREAMING_RAW_RVA {
                        sync_owns_streaming_raw = true;
                    }
                    writes.push(Write::new("sync", (image_offset, length)));
                }
            }
            if enabled(11) {
                writes.push(Write::new("update", update_spans[0]));
            }
            if enabled(13) {
                writes.push(Write::new("update", update_spans[1]));
            }
            if enabled(14) && !sync_owns_streaming_raw {
                writes.push(Write::new("update", update_spans[2]));
            }
            // The alloc module shares the heap entry only when host placement failed.
            if enabled(12) && !enabled(9) {
                writes.push(Write::new(
                    "alloc",
                    (velo_recomp::alloc::ALLOC_LCM_BUMP_RVA, 5),
                ));
            }
            let pairs = conflicts(&writes);
            assert!(pairs.is_empty(), "flags {flag_bits:#x}: {pairs:#x?}");
        }
    }
}
