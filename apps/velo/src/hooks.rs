//! Hooks in the title's own code, placed before it runs: the table for
//! the build is `velo_game::hooks`, the detours are the loader's, and
//! what a hook learns goes to the graphics side.

use crate::copyback;
use crate::first_person_fov;
use crate::hud_virtual;
use crate::thread_policy::WakeStats;
use crate::tupdate_trace;
use std::array;
use std::env;
use std::ffi::c_void;
use std::hint;
use std::mem;
use std::process;
use std::ptr;
use std::slice;
use std::sync::OnceLock;
use std::sync::TryLockError;
use std::sync::atomic;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::thread::Builder;
use velo_core::flight;
use velo_core::phase;
use velo_game::hooks;
use velo_game::hooks::AimVignette;
use velo_game::hooks::FrameRing;
use velo_game::hooks::Load;
use velo_game::hooks::ReadbackCalls;
use velo_game::hooks::SpinFixes;
use velo_game::hooks::TlasAudit;
use velo_game::hooks::UpscalerMode;
use velo_game::hooks::Viewports;
use velo_gpu::qa_remote;
use velo_gpu::uma_harvest;
use velo_hle::bvh;
use velo_hle::cardmem;
use velo_hle::cardzones;
use velo_hle::dlss;
use velo_hle::dlssfg;
use velo_hle::dlssfg::Camera;
use velo_hle::firstperson;
use velo_hle::modules::audio;
use velo_hle::modules::d3d12x;
use velo_hle::modules::dstorage;
use velo_hle::modules::xmem::XMemVirtualAlloc;
use velo_hle::pager;
use velo_hle::pager::Title;
use velo_hle::pieces;
use velo_hle::rainrange;
use velo_hle::reflex;
use velo_hle::rrtitle;
use velo_hle::rtultra;
use velo_hle::settings;
use velo_hle::slotfree;
use velo_hle::spin_floor;
use velo_hle::streamed;
use velo_hle::streamed::Windows;
use velo_hle::tablefill;
use velo_hle::texevents;
use velo_hle::wcdemand;
use velo_hle::wcheap;
use velo_hle::wcheap::Lock;
use velo_hle::wcheap::Resource;
use velo_loader::DetourError;
use velo_loader::callhook;
use velo_loader::callhook::Regs;
use velo_recomp::bridge;
use velo_tracy::Zone;

mod tupdate_hle;

static FENCE_WAIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static DEFAULT_COMPARE: AtomicUsize = AtomicUsize::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static FAST_HITS: AtomicU64 = AtomicU64::new(0);
static SPIN_HITS: AtomicU64 = AtomicU64::new(0);
static WAKE_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUT_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS: AtomicU64 = AtomicU64::new(0);

/// Installs the native fence wait on the supported retail build.
pub fn fence_wait(blake3_hex: &str, base: usize) {
    if !velo_hle::opt_fence_wait() {
        return;
    }
    let Some(hook) = hooks::hooks(blake3_hex).and_then(|value| value.fence_wait) else {
        tracing::debug!("hook: fence wait is unavailable for this build");
        return;
    };
    DEFAULT_COMPARE.store(base + hook.default_compare, Ordering::Relaxed);
    let this_wait = hook.wait;
    // SAFETY: this build's entry and signature are known, and the title
    // has not started yet.
    match unsafe {
        velo_loader::detour(
            base + this_wait.rva,
            this_wait.entry,
            this_wait.rip_relative,
            fence_wait_detour as *const () as usize,
            &FENCE_WAIT_ORIG,
        )
    } {
        Ok(()) => tracing::info!("hook: installed title fence wait"),
        Err(error) => tracing::warn!(%error, "hook: could not install title fence wait"),
    }
}

#[repr(C)]
struct FenceDesc {
    context: usize,
    compare: usize,
}

/// Safety-net `WaitOnAddress` timeout in `fence_wait_detour`. `fence::set()`
/// wakes waiters immediately via `WakeByAddressAll`, so this ceiling only
/// bounds recovery from an unexpected missed wake; 25 ms avoids 1 ms OS timer
/// wakeups on every 16-35 ms GPU-bound frame.
const FENCE_WAIT_TIMEOUT_MS: u32 = 25;

fn fence_reached(observed: u64, expected: u64) -> bool {
    observed.wrapping_sub(expected) & 0x0080_0000_0000_0000 == 0
}

extern "system" fn fence_wait_detour(
    object: *const c_void,
    expected: u64,
    descriptor: *const FenceDesc,
    chosen_mode: u8,
) {
    let fallback = || {
        FALLBACKS.fetch_add(1, Ordering::Relaxed);
        type Original = extern "system" fn(*const c_void, u64, *const FenceDesc, u8);
        // SAFETY: the installed detour saved the original with this ABI.
        let initial: Original = unsafe { mem::transmute(FENCE_WAIT_ORIG.load(Ordering::Acquire)) };
        initial(object, expected, descriptor, chosen_mode);
    };
    if object.is_null() || descriptor.is_null() {
        return fallback();
    }
    // SAFETY: the title passes a live descriptor for this call.
    let descriptor = unsafe { &*descriptor };
    if descriptor.context != 0 || descriptor.compare != DEFAULT_COMPARE.load(Ordering::Relaxed) {
        return fallback();
    }
    type Address = extern "system" fn(*const c_void) -> u64;
    // SAFETY: the title's live fence object has an address method at slot 12.
    let get_address: Address = unsafe {
        let vtable = *object.cast::<*const usize>();
        mem::transmute(*vtable.add(0x60 / size_of::<usize>()))
    };
    let address = get_address(object);
    if address == 0 || address & 7 != 0 {
        return fallback();
    }
    // SAFETY: the fence owns this aligned qword throughout the call.
    let value = unsafe { &*(address as *const AtomicU64) };
    let mut observed = value.load(Ordering::Acquire);
    if observed == u64::MAX {
        return fallback();
    }
    if fence_reached(observed, expected) {
        FAST_HITS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    for _ in 0..64 {
        hint::spin_loop();
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            SPIN_HITS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    loop {
        // SAFETY: `addr` is an aligned live fence qword and `observed` is a local u64.
        let woken = unsafe {
            velo_hle::wait_on_address(
                address as *const c_void,
                (&raw const observed).cast(),
                8,
                FENCE_WAIT_TIMEOUT_MS,
            )
        };
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            let hit = if woken { &WAKE_HITS } else { &TIMEOUT_HITS };
            let hits = hit.fetch_add(1, Ordering::Relaxed) + 1;
            if hits == 1 || (hits >= 64 && hits.is_power_of_two()) || hits.is_multiple_of(4096) {
                tracing::info!(
                    fast_hits = FAST_HITS.load(Ordering::Relaxed),
                    spin_hits = SPIN_HITS.load(Ordering::Relaxed),
                    wake_hits = WAKE_HITS.load(Ordering::Relaxed),
                    timeout_hits = TIMEOUT_HITS.load(Ordering::Relaxed),
                    timeouts = TIMEOUTS.load(Ordering::Relaxed),
                    fallbacks = FALLBACKS.load(Ordering::Relaxed),
                    "hook: title fence wait counters"
                );
            }
            return;
        }
        if !woken {
            TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Patches the title's constant buffer uploads in the image at `base` to
/// allocate on 256 bytes of the transient pool, if it is a build we have
/// them for (`velo_game::hooks::Hooks::constant_alignments`): a table's
/// constant view in the fed graphics heap is then on 256 bytes of its card
/// buffer, and bound where it is with no copy where no heap view reads it
/// (`velo_gpu`'s `draw::table_constants`). Without them such a view is
/// copied into the list's scratch memory there, as any view off 256 bytes
/// is. Call before the title runs.
pub fn constant_uploads(blake3_hex: &str, base: usize) {
    let Some(hooks) = hooks::hooks(blake3_hex).filter(|item| !item.constant_alignments.is_empty())
    else {
        tracing::warn!(
            "hook: none for this build (constant buffer uploads): tables' constant views are copied"
        );
        return;
    };
    let placed = hooks
        .constant_alignments
        .iter()
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet; `mov r8d, 10h` becomes
        // `mov r8d, 100h`.
        .filter(|&&rva| {
            match unsafe {
                velo_loader::patch(
                    base + rva,
                    &[0x41, 0xB8, 0x10, 0, 0, 0],
                    &[0x41, 0xB8, 0, 1, 0, 0],
                )
            } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("hook: constant alignment at title+{rva:#x} not patched: {e}");
                    false
                }
            }
        })
        .count();
    tracing::debug!(
        "hook: {placed} of {} constant buffer uploads allocate on 256 bytes of the transient pool (bound in place)",
        hooks.constant_alignments.len()
    );
}

/// Whether the title is in its mode without an audio output, as the last
/// [`audio_output_mode`] saw it.
static AUDIO_NO_OUTPUT: AtomicBool = AtomicBool::new(false);

/// Entered at `aud_engine_set_no_output_q(engine, on)`: says when the title
/// gives up on an audio output, and when it has one again after that.
unsafe extern "C" fn audio_output_mode(registers: *mut Regs) {
    // SAFETY: the thunk passes its saved registers.
    let enabled = unsafe { (*registers).rdx } & 0xFF != 0;
    let was = AUDIO_NO_OUTPUT.swap(enabled, Ordering::Relaxed);
    audio::set_no_audio_output(enabled);
    if enabled && !was {
        tracing::warn!(
            "audio: the title found no audio output it could use and runs without sound (it may stay silent until the playback device changes or the game restarts)"
        );
    } else if !enabled && was {
        tracing::info!("audio: the title has an output again");
    }
}

/// Points the early return of the title's audio mix, taken when it has no
/// output stream, at the function's own exit that gives the stream
/// manager's lock back, and says when the title runs without an output
/// (`velo_game::hooks::AudioMixUnlock`), if it is a build we have them
/// for. Without the first, once the title's setup of the playback device
/// has failed the audio thread waits for the lock forever and the title
/// breaks when an effect command buffer is full. Call before the title
/// runs.
pub fn audio_mix_unlock(blake3_hex: &str, base: usize) {
    let Some(p) = hooks::hooks(blake3_hex).and_then(|value| value.audio_mix_unlock.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (audio mix lock): without a playback device the title's audio stalls and it breaks"
        );
        return;
    };
    let this_no_output = &p.no_output;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet; `hook_entry` checks the prologue,
    // which is whole instructions without a relative operand.
    if let Err(e) = unsafe {
        callhook::hook_entry(
            base + this_no_output.rva,
            this_no_output.entry,
            audio_output_mode,
        )
    } {
        tracing::warn!("hook: audio output mode not watched: {e}");
    }
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; a read of its code.
    let tail = unsafe { slice::from_raw_parts((base + p.tail) as *const u8, p.tail_bytes.len()) };
    if tail != p.tail_bytes {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit at title+{:#x} is {tail:02x?}, expected {:02x?}",
            p.tail,
            p.tail_bytes
        );
        return;
    }
    let Some(updated) = p.patched() else {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit is out of a jump's reach"
        );
        return;
    };
    // SAFETY: as above, and no title code runs yet; a `je rel32` becomes
    // one of the same length to another exit of the same function.
    match unsafe { velo_loader::patch(base + p.rva, &p.bytes, &updated) } {
        Ok(()) => tracing::debug!(
            "hook: the audio mix gives the stream lock back when it has no output stream"
        ),
        Err(e) => tracing::warn!(
            "hook: audio mix lock at title+{:#x} not patched: {e}",
            p.rva
        ),
    }
}

/// Computes the 2 MiB-aligned UI memory pool size for two 3840x2160 legacy UI
/// surfaces plus two `w x h` RGBA8 64 KiB-tiled (`SW_64KB_D_X`, 128x128 px/tile)
/// UI targets. The title asserts at `+0x247AF2D` that at most `0x1FFFFF` bytes
/// remain unused in this pool (Issues #7 & #14).
pub fn ui_pool_bytes_for(w: u32, number: u32) -> u32 {
    ui_pool_bytes_for_layout((3840, 2160), (w, number))
}

pub(crate) fn ui_pool_bytes_for_layout(legacy: (u32, u32), output: (u32, u32)) -> u32 {
    let surface_64k = |(width, height): (u32, u32)| -> u64 {
        u64::from(width.div_ceil(128)) * u64::from(height.div_ceil(128)) * 65_536
    };
    let total = surface_64k(legacy) * 2 + surface_64k(output) * 2;
    total.next_multiple_of(2 << 20) as u32
}

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The settings collection's copy (`0x1D70750`), which every settings store
/// goes through (the init's apply, the runtime updates, the backups): its
/// last store of the video block and the `vzeroupper` after it (11 bytes).
/// The video settings start at collection `+0x450`, so the legacy UI flag is
/// at `+0x638` (settings `+0x1E8`, byte), the legacy UI size at
/// `+0x63C/+0x640` (`+0x1EC/+0x1F0`) and the output size at `+0x654/+0x658`
/// (`+0x204/+0x208`).
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str =
    "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
/// Padding (`int3`, 60 bytes from `0x55FF284`) between two functions, inside
/// the mapped code.
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;

/// Our code for the cave: the copy's store (as `vmovdqu`, the same store),
/// then the three settings as Series S has them, with `output` as the output,
/// and the jump back after the patched site.
fn settings_cave_bytes(
    base: usize,
    output: (u32, u32),
    legacy: (u32, u32),
    stage: Option<usize>,
) -> anyhow::Result<Vec<u8>> {
    let pair = |w: u32, number: u32| (u64::from(number) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // vmovdqu [rsi+0x638], ymm0
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]); // mov byte [rsi+0x638], 1
    if let Some(stage) = stage {
        // The same aligned pair is read by the redirected UI-size references.
        // Keeping one source of truth permits a later frame-boundary update.
        cave.extend_from_slice(&[0x48, 0x8b, 0x05]); // mov rax, [rip + disp32]
        let following = base + SETTINGS_CAVE as usize + cave.len() + 4;
        let displacement = i32::try_from(stage as i64 - following as i64)?;
        cave.extend_from_slice(&displacement.to_le_bytes());
    } else {
        cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, legacy size
        cave.extend_from_slice(&pair(legacy.0, legacy.1));
    }
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]); // mov [rsi+0x63c], rax
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, output size
    cave.extend_from_slice(&pair(output.0, output.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]); // mov [rsi+0x654], rax
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]); // vzeroupper
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64
        - (i64::from(SETTINGS_CAVE) + cave.len() as i64 + 5);
    cave.push(0xe9); // jmp back
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    anyhow::ensure!(
        cave.len() <= SETTINGS_CAVE_LEN,
        "settings cave code too long"
    );
    Ok(cave)
}

/// `jmp cave` and NOPs over the copy's last store.
fn settings_copy_bytes() -> anyhow::Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let destination = i64::from(SETTINGS_CAVE) - (i64::from(SETTINGS_COPY) + 5);
    site[1..5].copy_from_slice(&i32::try_from(destination)?.to_le_bytes());
    Ok(site)
}

/// Replace the allocator's `mov ecx, immediate` with a read of a mutable
/// size. The call stub preserves flags and has the same net stack effect.
fn ui_pool_load_stub(address: usize) -> Vec<u8> {
    let mut code = vec![0x48, 0xb9]; // mov rcx, address
    code.extend_from_slice(&(address as u64).to_le_bytes());
    code.extend_from_slice(&[0x8b, 0x09, 0xc3]); // mov ecx, [rcx]; ret
    code
}

/// Native output profile (GPL-3.0-or-later). Verify the mode, scale
/// and pool together before changing the mapped image or starting title threads.
pub unsafe fn ultrawide_output(
    digest: &str,
    base: usize,
    series_s: bool,
    output: (u32, u32),
    legacy: (u32, u32),
) -> anyhow::Result<()> {
    anyhow::ensure!(
        digest == RETAIL_BUILD,
        "unsupported build for native ultrawide output"
    );
    let chosen_mode = base + 0x0615_c100;
    let factor = base + 0x028f_1e7e;
    let (pool, stock_pool) = if series_s {
        (base + 0x0247_ad45, [0xb8, 0, 0, 0x20, 5])
    } else {
        (base + 0x0247_ad4a, [0xb9, 0, 0, 0, 4])
    };
    // SAFETY: the caller holds the mapped retail image, identified above.
    unsafe {
        let stock_mode = (chosen_mode as *const [u8; 16]).read_unaligned();
        anyhow::ensure!(
            blake3::hash(&stock_mode).to_hex().as_str()
                == "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf",
            "unexpected SDR mode"
        );
        let stock_scale = (2.0f32 / 3.0).to_le_bytes();
        anyhow::ensure!(
            (factor as *const [u8; 4]).read_unaligned() == stock_scale,
            "unexpected temporal scale"
        );
        anyhow::ensure!(
            (pool as *const [u8; 5]).read_unaligned() == stock_pool,
            "unexpected UI pool"
        );
        let duplicate = base + SETTINGS_COPY as usize;
        let cave = base + SETTINGS_CAVE as usize;
        let stock_copy = (duplicate as *const [u8; SETTINGS_COPY_LEN]).read_unaligned();
        anyhow::ensure!(
            blake3::hash(&stock_copy).to_hex().as_str() == STOCK_SETTINGS_COPY,
            "unexpected settings copy"
        );
        let code = settings_cave_bytes(base, output, legacy, hud_virtual::stage_address())?;
        let jump = settings_copy_bytes()?;
        anyhow::ensure!(
            (cave as *const [u8; SETTINGS_CAVE_LEN]).read_unaligned() == [0xcc; SETTINGS_CAVE_LEN],
            "unexpected settings padding"
        );
        let mut new_mode = stock_mode;
        new_mode[..4].copy_from_slice(&output.0.to_le_bytes());
        new_mode[4..8].copy_from_slice(&output.1.to_le_bytes());
        let mut new_pool = stock_pool;
        new_pool[1..].copy_from_slice(&ui_pool_bytes_for_layout(legacy, output).to_le_bytes());
        velo_loader::patch(cave, &[0xcc; SETTINGS_CAVE_LEN][..code.len()], &code)?;
        velo_loader::patch(duplicate, &stock_copy, &jump)?;
        velo_loader::patch(chosen_mode, &stock_mode, &new_mode)?;
        velo_loader::patch(factor, &stock_scale, &1.0f32.to_le_bytes())?;
        if let Some(address) = hud_virtual::pool_address() {
            // A live resize may temporarily need the previous layout's pool.
            // The title's assert assumes the pool is within 2 MiB of the
            // exact current allocation, which is not true if it has grown.
            let check = base + 0x0247_af2b;
            let stock_check = [0x76, 0x01];
            let oversized_ok = [0xeb, 0x01];
            anyhow::ensure!(
                (check as *const [u8; 2]).read_unaligned() == stock_check,
                "unexpected UI pool size check"
            );
            // SAFETY: the aligned writable word belongs to our HUD storage;
            // the stub is installed before title threads start.
            (address as *mut AtomicU32)
                .write(AtomicU32::new(ui_pool_bytes_for_layout(legacy, output)));
            velo_loader::call_stub(pool, &stock_pool, &ui_pool_load_stub(address))?;
            velo_loader::patch(check, &stock_check, &oversized_ok)?;
        } else {
            velo_loader::patch(pool, &stock_pool, &new_pool)?;
        }
    }
    Ok(())
}

/// Patches the Series X (`+0x247AD4A`) and Series S (`+0x247AD45`) UI memory
/// pool sizes in the retail build when a custom output resolution is requested,
/// preventing the `+0x247AF2D` (`exit -2147483645`) assert at `System Init`.
pub fn ui_pool_for_resolution(blake3_hex: &str, base: usize, series_s: bool, (w, h): (u32, u32)) {
    const UI_POOL_X: usize = 0x0247_AD4A; // mov ecx, 0x04000000 (64 MiB)
    const UI_POOL_S: usize = 0x0247_AD45; // mov eax, 0x05200000 (82 MiB)
    if blake3_hex != RETAIL_BUILD {
        return;
    }
    // Stock Series X @ 3840x2160 (legacy flag 0) and Stock Series S @ 1920x1080 need no patch.
    if (!series_s && (w, h) == (3840, 2160)) || (series_s && (w, h) == (1920, 1080)) {
        return;
    }
    let pool = ui_pool_bytes_for(w, h);
    let raw_bytes = pool.to_le_bytes();
    let (rva, expected, replacement) = if series_s {
        (
            UI_POOL_S,
            [0xB8, 0x00, 0x00, 0x20, 0x05],
            [0xB8, raw_bytes[0], raw_bytes[1], raw_bytes[2], raw_bytes[3]],
        )
    } else {
        (
            UI_POOL_X,
            [0xB9, 0x00, 0x00, 0x00, 0x04],
            [0xB9, raw_bytes[0], raw_bytes[1], raw_bytes[2], raw_bytes[3]],
        )
    };
    // SAFETY: verified retail build hash and exact stock opcode bytes before patching.
    match unsafe { velo_loader::patch(base + rva, &expected, &replacement) } {
        Ok(()) => {
            tracing::info!(
                width = w,
                height = h,
                pool_mb = pool >> 20,
                "hook: UI memory pool patched for custom resolution"
            );
            println!(
                "resolution     UI memory pool adjusted to {} MiB for {w}x{h}",
                pool >> 20
            );
        }
        Err(e) => {
            tracing::warn!("hook: UI pool at title+{rva:#x} not patched: {e}");
        }
    }
}

#[cfg(test)]
mod ui_pool_tests {
    use super::{SETTINGS_CAVE, settings_cave_bytes, ui_pool_bytes_for, ui_pool_bytes_for_layout};

    #[test]
    fn settings_copy_reads_the_shared_hud_size() {
        let base = 0x1_4000_0000usize;
        let stage = base + 0x0800_0000;
        let cave = settings_cave_bytes(base, (3440, 1440), (5160, 2160), Some(stage)).unwrap();
        let load = cave
            .windows(3)
            .position(|raw_bytes| raw_bytes == [0x48, 0x8b, 0x05])
            .unwrap();
        let displacement = i32::from_le_bytes(cave[load + 3..load + 7].try_into().unwrap());
        let following = base + SETTINGS_CAVE as usize + load + 7;
        assert_eq!(
            following.checked_add_signed(displacement as isize),
            Some(stage)
        );
    }

    #[test]
    fn native_5k2k_settings_cave_writes_the_full_output_size() {
        let base = 0x1_4000_0000usize;
        let mut output_store = vec![0x48, 0xb8];
        output_store.extend_from_slice(&5120u32.to_le_bytes());
        output_store.extend_from_slice(&2160u32.to_le_bytes());
        output_store.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]);

        for stage in [None, Some(base + 0x0800_0000)] {
            let cave = settings_cave_bytes(base, (5120, 2160), (3840, 2160), stage).unwrap();
            assert!(
                cave.windows(output_store.len())
                    .any(|raw_bytes| raw_bytes == output_store)
            );
        }
    }

    #[test]
    fn native_3840x1600_settings_cave_writes_the_full_output_size() {
        let base = 0x1_4000_0000usize;
        let mut output_store = vec![0x48, 0xb8];
        output_store.extend_from_slice(&3840u32.to_le_bytes());
        output_store.extend_from_slice(&1600u32.to_le_bytes());
        output_store.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]);

        for stage in [None, Some(base + 0x0800_0000)] {
            let cave = settings_cave_bytes(base, (3840, 1600), (3840, 2160), stage).unwrap();
            assert!(
                cave.windows(output_store.len())
                    .any(|raw_bytes| raw_bytes == output_store)
            );
        }
    }

    #[test]
    fn ui_pool_matches_known_console_and_1440p_sizes() {
        assert_eq!(ui_pool_bytes_for(1920, 1080), 0x0520_0000); // 82 MiB (exact Series S stock)
        assert_eq!(ui_pool_bytes_for(2560, 1440), 0x05E0_0000); // 94 MiB (1440p)
        assert_eq!(ui_pool_bytes_for(3840, 2160), 0x0800_0000); // 128 MiB (4K S)
        assert_eq!(ui_pool_bytes_for(1664, 936), 0x04E0_0000); // 78 MiB
        assert_eq!(ui_pool_bytes_for(1280, 720), 0x0480_0000); // 72 MiB
        assert_eq!(
            ui_pool_bytes_for_layout((5160, 2160), (3440, 1440)),
            128 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2160), (3440, 1440)),
            106 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((7680, 2160), (5120, 1440)),
            188 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2160), (5120, 1440)),
            124 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2160), (5120, 2160)),
            150 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2160), (3840, 1600)),
            114 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2400), (2560, 1600)),
            104 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2160), (2560, 1600)),
            98 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2400), (1920, 1200)),
            90 << 20
        );
        assert_eq!(
            ui_pool_bytes_for_layout((3840, 2160), (1920, 1200)),
            84 << 20
        );
    }
}

/// The write-combined heap's size given to the title in place of the
/// console's: the most its allocator's u32 offsets hold, on the heap's
/// 2 MiB pages.
const WC_HEAP: u64 = 0xF000_0000;
/// The alias pool's pages given to the title in place of the console's
/// (4 GiB minus 64 KiB, max that survives the title's 32-bit `shl ecx, 16`;
/// virtual reservation only — fixes Series X 4K Ultra `+0x2473E88`, #4585).
const ALIAS_PAGES: u32 = 0xFFFF;

/// `xmem_extheap_alloc_vfn` and `xmem_extheap_free_vfn` as they were.
static WC_HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);
static WC_HEAP_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_extheap_alloc_vfn(allocator, size, align)`: the
/// function as it was, then the pages of what it handed out are committed
/// if the allocator is the write-combined heap's (`velo_gpu::wcdemand`).
extern "system" fn wc_heap_alloc(allocator: u64, size: u64, alignment: u64) -> u64 {
    // SAFETY: the function as it was, with its arguments.
    let initial: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { mem::transmute(WC_HEAP_ALLOC.load(Ordering::Acquire)) };
    let location = initial(allocator, size, alignment);
    wcdemand::allocated(allocator as usize, location as usize, size as usize);
    location
}

/// In place of `xmem_extheap_free_vfn(allocator, address)`: the pages only
/// this allocation holds are given back, then the function as it was.
extern "system" fn wc_heap_free(allocator: u64, location: u64) -> u64 {
    wcdemand::freeing(allocator as usize, location as usize);
    // SAFETY: the function as it was, with its arguments; its `rax` is passed back.
    let initial: extern "system" fn(u64, u64) -> u64 =
        unsafe { mem::transmute(WC_HEAP_FREE.load(Ordering::Acquire)) };
    initial(allocator, location)
}

/// Gives the title's write-combined heap and its alias pool room past the
/// console's (`velo_game::hooks::Capacities`), in the image at `base`,
/// if it is a build we have them for. Both are sized for the console's
/// memory, by the model the title sees, and the title stops at a break
/// when its render targets do not fit: at the render sizes and quality
/// options this host is given they do not (the pool's placer wanted 811
/// and 1293 MiB of its 710; the heap had no range for a target of the
/// output's size). Here neither size is memory: the heap is a reservation
/// committed as the title allocates from it (`velo_gpu::wcdemand`), and
/// the pool's pages are a section never committed, its targets and buffers
/// on the card only (`velo_gpu::regions`).
///
/// The pool's page numbers lie in a table in the image with room for 1 GiB
/// of pages, so the table moves to memory of ours near the image and the
/// four instructions that address it are aimed there; without that the
/// pool keeps the console's size. Call before the title runs.
/// `slot_ensure` as it was, and the title's lock functions and the range
/// allocator's lock token, as addresses (`velo_game::hooks::RangeAllocator`).
static SLOT_ENSURE: AtomicUsize = AtomicUsize::new(0);
static RANGE_LOCK: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// In place of `slot_ensure(owner, size, slot)`: the function, with the range
/// allocator's lock held from its unlocked size check to its last allocation, so
/// two workers cannot both allocate a slot's live node. The lock is the title's
/// own and recursive: the frees and allocations inside take it again as they did.
extern "system" fn slot_ensuring(holder: u64, size: u64, slot: u64) -> u64 {
    let [lock_fn, unlock_fn, lock] = [0, 1, 2].map(|item| RANGE_LOCK[item].load(Ordering::Acquire));
    // SAFETY: the title's function as it was and its lock functions, whose
    // addresses were stored before the detour was placed; the registers reach
    // the function as its caller set them.
    unsafe {
        let initial: extern "system" fn(u64, u64, u64) -> u64 =
            mem::transmute(SLOT_ENSURE.load(Ordering::Acquire));
        let enter: extern "system" fn(usize) = mem::transmute(lock_fn);
        let leave: extern "system" fn(usize) = mem::transmute(unlock_fn);
        enter(lock);
        let result = initial(holder, size, slot);
        leave(lock);
        result
    }
}

/// Detours the title's `slot_ensure` in the image at `base` to run under its
/// range allocator's lock, if it is a build we have the offsets for
/// (`velo_game::hooks::RangeAllocator`). Without it two workers can link one
/// node twice, and the title hangs minutes to hours into play at a busy place
/// and ends at its watchdog. Call before the title runs.
pub fn range_allocator(blake3_hex: &str, base: usize) {
    let Some(r) = hooks::hooks(blake3_hex).and_then(|value| value.range_allocator) else {
        tracing::warn!("hook: none for this build (range allocator): its race can hang the title");
        return;
    };
    for (index, image_offset) in [r.lock_fn, r.unlock_fn, r.lock].into_iter().enumerate() {
        RANGE_LOCK[index].store(base + image_offset, Ordering::Release);
    }
    let f = r.slot_ensure;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // `detour` compares the entry's bytes; no title code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            slot_ensuring as *const () as usize,
            &SLOT_ENSURE,
        )
    } {
        Ok(()) => tracing::info!(
            "hook: range allocator's slot_ensure at title+{:#x} runs under its lock",
            f.rva
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's slot_ensure at title+{:#x} not placed: {e}; its race can hang the title",
            f.rva
        ),
    }
    // SAFETY: mapped title image, before any title thread runs.
    unsafe { range_allocator_node_check_patch(blake3_hex, base) };
}

/// One-byte hardening of the title range allocator's `is_node(i)` check at
/// `title+0xAD_52E2` (`je` `0x74` -> `jbe` `0x76`), rejecting indices past
/// the node array (including `-1` / `0xFFFF`) instead of corrupting the heap.
/// Default ON unless `VELO_RANGE_PATCH=0`. Byte-verified against both the
/// 31-byte check and the 25-byte head initializer before writing.
unsafe fn range_allocator_node_check_patch(blake3_hex: &str, base: usize) {
    if env::var("VELO_RANGE_PATCH").ok().as_deref().map(str::trim) == Some("0") {
        return;
    }
    if !blake3_hex
        .to_ascii_lowercase()
        .starts_with("b99f876b74d4a77f")
    {
        return;
    }
    const NODE_CHECK: usize = 0xAD_52D0;
    const NODE_CHECK_CODE: [u8; 31] = [
        0x31, 0xC0, 0x66, 0x39, 0x0D, 0x55, 0x9D, 0x5B, 0x08, 0x77, 0x13, 0x66, 0x39, 0x0D, 0x4E,
        0x9D, 0x5B, 0x08, 0x74, 0x0A, 0x66, 0x39, 0x0D, 0x47, 0x9D, 0x5B, 0x08, 0x0F, 0x95, 0xC0,
        0xC3,
    ];
    const NODE_CHECK_JE: usize = NODE_CHECK + 18;
    const INIT_HEADS: usize = 0x5BA_929B;
    const INIT_HEADS_CODE: [u8; 25] = [
        0x8B, 0x0D, 0x7B, 0x5D, 0x4E, 0x03, 0x8D, 0x51, 0xFE, 0xFF, 0xC9, 0x66, 0x89, 0x15, 0x83,
        0x5D, 0x4E, 0x03, 0x66, 0x89, 0x0D, 0x7E, 0x5D, 0x4E, 0x03,
    ];
    // SAFETY: mapped title image; read-only verification before writing.
    let (check_ok, initial_ok) = unsafe {
        (
            slice::from_raw_parts((base + NODE_CHECK) as *const u8, NODE_CHECK_CODE.len())
                == NODE_CHECK_CODE,
            slice::from_raw_parts((base + INIT_HEADS) as *const u8, INIT_HEADS_CODE.len())
                == INIT_HEADS_CODE,
        )
    };
    if !check_ok || !initial_ok {
        return;
    }
    // SAFETY: verified known build and code bytes; no title threads running yet.
    match unsafe { velo_loader::patch(base + NODE_CHECK_JE, &[0x74], &[0x76]) } {
        Ok(()) => tracing::info!(
            "hook: range allocator node check at title+{NODE_CHECK_JE:#x} `je` -> `jbe` (rejects out-of-bounds/0xFFFF links)"
        ),
        Err(e) => tracing::warn!("hook: range allocator node check patch skipped: {e}"),
    }
}

const FRAME_RING_MIN_PAGES: u32 = 32;
/// Hard upper bound proved by the packed 32-bit per-context transient quota word
/// (`0x49b0`, `0x31b90`, `0x4deb640`, `0x55cc030`, `0x57300`, `0x94460`, `0x2483f40`):
/// `quota` (bits 0..7), `used` (bits 8..15), and `borrowed` (bits 16..23) are
/// 8-bit unsigned fields. Keeping `page_count <= 255` guarantees
/// `page_count - 4 <= 251` across all rank budgets and global borrow reserve.
const FRAME_RING_MAX_PAGES: u32 = 255;
const FRAME_RING_FALLBACK_PAGES: u32 = 32;
const FRAME_RING_MIN_PAGE_KB: u32 = 64;
const FRAME_RING_MAX_PAGE_KB: u32 = 4096;
const FRAME_RING_FALLBACK_PAGE_BYTES: u32 = 256 * 1024;
/// Joint transient pool cap (`256 MiB`): strictly below `u32::MAX` for
/// `FUN_14247ac20`'s 32-bit `page_size * page_count`, keeps `FUN_141e86440`'s
/// stack physical-page array under 64 KiB, and preserves process commit headroom.
const FRAME_RING_MAX_POOL_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameRingConfig {
    pages: Option<u32>,
    page_bytes: Option<u32>,
    pages_clamped_from: Option<u32>,
    page_kb_adjusted_from: Option<u32>,
}

struct FrameRingAt {
    fr: FrameRing,
    base: usize,
    cfg: FrameRingConfig,
}

static FRAME_RING_AT: OnceLock<FrameRingAt> = OnceLock::new();
static FRAME_RING_INIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static FRAME_RING_APPLIED: AtomicBool = AtomicBool::new(false);

fn parse_frame_ring_pages(value: Option<&str>) -> Result<Option<(u32, Option<u32>)>, String> {
    let Some(raw_value) = value else {
        return Ok(None);
    };
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(None),
        _ => match trimmed.parse::<u32>() {
            Ok(0) => Ok(None),
            Ok(n) => {
                let clamped = n.clamp(FRAME_RING_MIN_PAGES, FRAME_RING_MAX_PAGES);
                Ok(Some((clamped, (clamped != n).then_some(n))))
            }
            Err(_) => Err(format!("invalid VELO_FRAME_RING_PAGES={raw_value:?}")),
        },
    }
}

fn parse_frame_ring_page_kb(value: Option<&str>) -> Result<Option<(u32, Option<u32>)>, String> {
    let Some(raw_value) = value else {
        return Ok(None);
    };
    let trimmed = raw_value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(None),
        _ => match trimmed.parse::<u32>() {
            Ok(0) => Ok(None),
            Ok(kb) => {
                let clamped = kb.clamp(FRAME_RING_MIN_PAGE_KB, FRAME_RING_MAX_PAGE_KB);
                let aligned_kb = ((clamped + 63) & !63).min(FRAME_RING_MAX_PAGE_KB);
                Ok(Some((aligned_kb * 1024, (aligned_kb != kb).then_some(kb))))
            }
            Err(_) => Err(format!("invalid VELO_FRAME_RING_PAGE_KB={raw_value:?}")),
        },
    }
}

fn parse_frame_ring_config(
    pages_environment: Option<&str>,
    page_kb_environment: Option<&str>,
) -> (Option<FrameRingConfig>, Vec<String>) {
    let mut warnings = Vec::new();
    let (pages, pages_clamped_from) = match parse_frame_ring_pages(pages_environment) {
        Ok(Some((p, origin))) => (Some(p), origin),
        Ok(None) => (None, None),
        Err(error) => {
            warnings.push(error);
            (None, None)
        }
    };
    let (page_bytes, page_kb_adjusted_from) = match parse_frame_ring_page_kb(page_kb_environment) {
        Ok(Some((b, origin))) => (Some(b), origin),
        Ok(None) => (None, None),
        Err(error) => {
            warnings.push(error);
            (None, None)
        }
    };
    if pages.is_none() && page_bytes.is_none() {
        (None, warnings)
    } else {
        (
            Some(FrameRingConfig {
                pages,
                page_bytes,
                pages_clamped_from,
                page_kb_adjusted_from,
            }),
            warnings,
        )
    }
}

/// Resolves the final `(page_count, page_size_bytes, budget_capped)` pair from
/// the title's boot values and user config, enforcing 8-bit `page_count <= 255`,
/// 64 KiB `page_size` alignment, and the `256 MiB` total transient pool budget.
fn resolve_frame_ring_values(
    stock_pages: u32,
    stock_page_bytes: u32,
    config: FrameRingConfig,
) -> (u32, u32, bool) {
    let effective_pages = if stock_pages == 0 {
        FRAME_RING_FALLBACK_PAGES
    } else {
        stock_pages
    };
    let effective_page_bytes = if stock_page_bytes == 0 {
        FRAME_RING_FALLBACK_PAGE_BYTES
    } else {
        (stock_page_bytes.saturating_add(0xFFFF) & !0xFFFF).max(FRAME_RING_MIN_PAGE_KB * 1024)
    };
    let pages = config
        .pages
        .unwrap_or(effective_pages)
        .clamp(FRAME_RING_MIN_PAGES, FRAME_RING_MAX_PAGES);
    let mut page_bytes = config
        .page_bytes
        .unwrap_or(effective_page_bytes)
        .saturating_add(0xFFFF)
        & !0xFFFF;
    page_bytes = page_bytes.max(FRAME_RING_MIN_PAGE_KB * 1024);

    let mut budget_capped = false;
    if u64::from(pages) * u64::from(page_bytes) > FRAME_RING_MAX_POOL_BYTES {
        let maximum_per_page = (FRAME_RING_MAX_POOL_BYTES / u64::from(pages)) & !0xFFFF;
        page_bytes = (maximum_per_page as u32).max(FRAME_RING_MIN_PAGE_KB * 1024);
        budget_capped = true;
    }
    (pages, page_bytes, budget_capped)
}

/// Verifies both the `FUN_142478440` prologue bytes and the `0x2478465`
/// `call 0x145caba60; mov eax, [page_size]` anchor bytes against the mapped image.
fn frame_ring_site_matches(
    frame_ring: &FrameRing,
    prologue_bytes: &[u8],
    anchor_bytes: &[u8],
) -> bool {
    if prologue_bytes != frame_ring.graphics_init.entry || anchor_bytes != frame_ring.anchor_bytes {
        return false;
    }
    if anchor_bytes.len() < 11 || anchor_bytes[0] != 0xE8 || anchor_bytes[5..7] != [0x8B, 0x05] {
        return false;
    }
    let disp = i32::from_le_bytes([
        anchor_bytes[7],
        anchor_bytes[8],
        anchor_bytes[9],
        anchor_bytes[10],
    ]) as i64;
    let target = frame_ring.anchor_rva as i64 + anchor_bytes.len() as i64 + disp;
    target == frame_ring.page_size as i64
}

extern "system" fn frame_ring_graphics_init() -> u64 {
    let initial: extern "system" fn() -> u64 =
        unsafe { mem::transmute(FRAME_RING_INIT_ORIG.load(Ordering::Acquire)) };
    if let Some(location) = FRAME_RING_AT.get()
        && !FRAME_RING_APPLIED.swap(true, Ordering::AcqRel)
    {
        let size_pointer = (location.base + location.fr.page_size) as *mut u32;
        let count_pointer = (location.base + location.fr.page_count) as *mut u32;
        // SAFETY: `page_size` and `page_count` are aligned title globals written
        // once before `FUN_142478440` and read inside it during single-threaded boot.
        let (old_page_bytes, old_pages) = unsafe {
            (
                size_pointer.read_unaligned(),
                count_pointer.read_unaligned(),
            )
        };
        let (new_pages, new_page_bytes, budget_capped) =
            resolve_frame_ring_values(old_pages, old_page_bytes, location.cfg);
        unsafe {
            size_pointer.write_unaligned(new_page_bytes);
            count_pointer.write_unaligned(new_pages);
        }
        let old_mib = (u64::from(if old_pages == 0 {
            FRAME_RING_FALLBACK_PAGES
        } else {
            old_pages
        }) * u64::from(if old_page_bytes == 0 {
            FRAME_RING_FALLBACK_PAGE_BYTES
        } else {
            old_page_bytes
        })) >> 20;
        let new_mib = (u64::from(new_pages) * u64::from(new_page_bytes)) >> 20;
        if budget_capped {
            tracing::warn!(
                "hook: frame_ring capped page_size to {} KiB so {} pages fit within {} MiB budget",
                new_page_bytes >> 10,
                new_pages,
                FRAME_RING_MAX_POOL_BYTES >> 20,
            );
        }
        tracing::info!(
            "hook: frame_ring transient pool {}x{} KiB ({old_mib} MiB) -> {}x{} KiB ({new_mib} MiB)",
            old_pages,
            old_page_bytes >> 10,
            new_pages,
            new_page_bytes >> 10,
        );
    }
    initial()
}

/// Installs the opt-in `VELO_FRAME_RING_PAGES` / `VELO_FRAME_RING_PAGE_KB`
/// boot hook on `FUN_142478440` (`rdev_graphics_init_q`). Default is OFF
/// (neither env set or both `0` -> no detour placed).
pub fn frame_ring(blake3_hex: &str, base: usize) {
    let pages_environment = env::var("VELO_FRAME_RING_PAGES").ok();
    let page_kb_environment = env::var("VELO_FRAME_RING_PAGE_KB").ok();
    let (cfg, warnings) =
        parse_frame_ring_config(pages_environment.as_deref(), page_kb_environment.as_deref());
    for w in warnings {
        tracing::warn!("hook: frame_ring ignoring {w}");
    }
    let Some(cfg) = cfg else {
        return;
    };
    if let Some(orig) = cfg.pages_clamped_from {
        tracing::warn!(
            "hook: VELO_FRAME_RING_PAGES={orig} clamped to {} (8-bit packed transient quota ceiling is {FRAME_RING_MAX_PAGES}; floor is {FRAME_RING_MIN_PAGES})",
            cfg.pages.unwrap_or(FRAME_RING_MAX_PAGES),
        );
    }
    if let Some(orig) = cfg.page_kb_adjusted_from {
        tracing::warn!(
            "hook: VELO_FRAME_RING_PAGE_KB={orig} adjusted to {} KiB (64 KiB aligned, {FRAME_RING_MIN_PAGE_KB}..={FRAME_RING_MAX_PAGE_KB} KiB)",
            cfg.page_bytes.unwrap_or(0) >> 10,
        );
    }
    let Some(fr) = hooks::hooks(blake3_hex).and_then(|value| value.frame_ring) else {
        tracing::warn!("hook: none for this build (frame_ring)");
        return;
    };
    // SAFETY: title image is mapped at `base` and idle before title runs.
    let prologue = unsafe {
        slice::from_raw_parts(
            (base + fr.graphics_init.rva) as *const u8,
            fr.graphics_init.entry.len(),
        )
    };
    let anchor = unsafe {
        slice::from_raw_parts((base + fr.anchor_rva) as *const u8, fr.anchor_bytes.len())
    };
    if !frame_ring_site_matches(&fr, prologue, anchor) {
        tracing::warn!(
            "hook: frame_ring bytes at title+{:#x} / title+{:#x} do not match table; skipping",
            fr.graphics_init.rva,
            fr.anchor_rva,
        );
        return;
    }
    let _ = FRAME_RING_AT.set(FrameRingAt { fr, base, cfg });
    // SAFETY: bytes verified above; no title threads run yet.
    match unsafe {
        velo_loader::detour(
            base + fr.graphics_init.rva,
            fr.graphics_init.entry,
            fr.graphics_init.rip_relative,
            frame_ring_graphics_init as *const () as usize,
            &FRAME_RING_INIT_ORIG,
        )
    } {
        Ok(()) => tracing::info!(
            "hook: frame_ring armed on title+{:#x} (pages={:?}, page_kb={:?})",
            fr.graphics_init.rva,
            cfg.pages,
            cfg.page_bytes.map(|b| b >> 10),
        ),
        Err(e) => tracing::warn!(
            "hook: frame_ring detour at title+{:#x} failed: {e}",
            fr.graphics_init.rva
        ),
    }
}

pub fn capacities(blake3_hex: &str, base: usize) {
    frame_ring(blake3_hex, base);
    let Some(c) = hooks::hooks(blake3_hex).and_then(|value| value.capacities.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (capacities): the write-combined heap and the alias pool are the console's"
        );
        return;
    };
    velo_hle::title_wc_heap(base + c.wc_heap_allocator);
    // The heap committed as it is used: both entries hooked, or the heap
    // stays the title's own commit (at the size patched below).
    let entries = [
        (
            "xmem_extheap_alloc_vfn",
            c.wc_heap_alloc,
            wc_heap_alloc as *const () as usize,
            &WC_HEAP_ALLOC,
        ),
        (
            "xmem_extheap_free_vfn",
            c.wc_heap_free,
            wc_heap_free as *const () as usize,
            &WC_HEAP_FREE,
        ),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = entries
        .iter()
        .find(|(_, f, ..)| unsafe { slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    match differs {
        Some((name, f, ..)) => tracing::warn!(
            "hook: {name} at title+{:#x} is not the code the table names",
            f.rva
        ),
        None => {
            // SAFETY: the table is for this exact image (its hash), mapped at `base`, its
            // entries compared above, and no title code runs yet. The alloc's detour goes
            // first: alone it commits pages that are committed already.
            let positioned = entries.iter().all(|&(name, f, hook, initial)| {
                match unsafe {
                    velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial)
                } {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                        false
                    }
                }
            });
            if positioned {
                wcdemand::arm(base + c.wc_heap_allocator);
                tracing::debug!(
                    "hook: write-combined heap reserved, committed as the title allocates from it"
                );
            }
        }
    }
    // SAFETY (every patch below): the table is for this exact image (its
    // hash), mapped at `base`; each patch replaces bytes it compares
    // first with as many, and no title code runs yet.
    let heap = c
        .wc_heap
        .iter()
        .filter(|&&(rva, size)| {
            match unsafe {
                velo_loader::patch(base + rva, &size.to_le_bytes(), &WC_HEAP.to_le_bytes())
            } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(
                        "hook: write-combined heap size at title+{rva:#x} not patched: {e}"
                    );
                    false
                }
            }
        })
        .count();
    tracing::debug!(
        "hook: write-combined heap of {WC_HEAP:#x} bytes in {heap} of {} rows of the title's sizes",
        c.wc_heap.len()
    );

    let table = match velo_loader::near_data(base + c.alias_page_table, ALIAS_PAGES as usize * 8) {
        Ok(table) => table,
        Err(e) => {
            tracing::warn!("hook: alias pool not enlarged: {e}");
            return;
        }
    };
    // An instruction that addresses the table, aimed at `to`.
    let lea = |image_offset: usize, head: [u8; 3], destination: usize| -> Option<[u8; 7]> {
        let disp = i32::try_from(destination as i64 - (base + image_offset + 7) as i64).ok()?;
        let mut code = [0u8; 7];
        code[..3].copy_from_slice(&head);
        code[3..].copy_from_slice(&disp.to_le_bytes());
        Some(code)
    };
    let picture = base + c.alias_page_table;
    let mut moved = 0;
    for &(rva, head) in &c.alias_page_table_uses {
        let finished = match (lea(rva, head, picture), lea(rva, head, table)) {
            (Some(previous), Some(updated)) => {
                unsafe { velo_loader::patch(base + rva, &previous, &updated) }
                    .map_err(|error| error.to_string())
            }
            _ => Err("the table of ours is out of reach".to_owned()),
        };
        if let Err(e) = finished {
            tracing::warn!(
                "hook: alias pool not enlarged: its page table's use at title+{rva:#x}: {e}"
            );
            break;
        }
        moved += 1;
    }
    if moved < c.alias_page_table_uses.len() {
        // All four or none: the page allocation fills the table the placer reads.
        for &(image_offset, head) in &c.alias_page_table_uses[..moved] {
            if let (Some(previous), Some(updated)) = (
                lea(image_offset, head, picture),
                lea(image_offset, head, table),
            ) {
                // SAFETY: as above; the bytes written a moment ago.
                let _ = unsafe { velo_loader::patch(base + image_offset, &updated, &previous) };
            }
        }
        return;
    }
    let pages = c
        .alias_pages
        .iter()
        .filter(|&&(rva, opcode, count)| {
            let code = |number: u32| {
                let mut code = [opcode; 5];
                code[1..].copy_from_slice(&number.to_le_bytes());
                code
            };
            match unsafe { velo_loader::patch(base + rva, &code(count), &code(ALIAS_PAGES)) } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(
                        "hook: alias pool page count at title+{rva:#x} not patched: {e}"
                    );
                    false
                }
            }
        })
        .count();
    if pages > 0 {
        velo_hle::alias_pool_pages(ALIAS_PAGES as usize);
    }
    tracing::debug!(
        "hook: alias pool of {ALIAS_PAGES:#x} pages ({} MiB) in {pages} of {} console models' counts, its page table moved to {table:#x}",
        ALIAS_PAGES as usize >> 4,
        c.alias_pages.len()
    );
}

/// The title's functions as they were, for the detours below, and where
/// its globals for the pager's windows are.
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static RELEASE_MAP: AtomicUsize = AtomicUsize::new(0);
static VERTEX_FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WINDOW_GLOBALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// The pager's windows as the title's globals hold them now.
fn pager_windows() -> Windows {
    // SAFETY: the title's globals, eight bytes each, in its mapped image
    // (their addresses were stored before any detour could run).
    let read = |number: usize| unsafe {
        (WINDOW_GLOBALS[number].load(Ordering::Relaxed) as *const usize).read_volatile()
    };
    Windows {
        cpu: read(0),
        size: read(1),
        gpu: read(2),
    }
}

/// The physical chunks of a resource map as the title lays it out: counts
/// of virtual and physical chunks at +0 and +1, chunks of 24 bytes
/// `{source, destination, size}` from +16, the physical ones after the
/// virtual ones; (destination, size) of each.
///
/// # Safety
/// `map` is a resource map the title passed to one of its functions, alive
/// for the call.
unsafe fn physical_chunks(mapping: *const u8) -> Vec<(usize, usize)> {
    // SAFETY: by the contract, the header and the chunks it counts.
    unsafe {
        let (virtuals, physicals) = (
            usize::from(mapping.read()),
            usize::from(mapping.add(1).read()),
        );
        (virtuals..virtuals + physicals)
            .map(|index| {
                let chunk = mapping.add(16 + 24 * index).cast::<u64>();
                (
                    chunk.add(1).read_unaligned() as usize,
                    chunk.add(2).read_unaligned() as usize,
                )
            })
            .collect()
    }
}

/// In place of `xmem_pager_writeback_ranges_if_unaliased_q(map)`, with the
/// layer's allocator in the pager's place (`velo_gpu::pager`): the map's
/// physical chunks are final. The title's function does nothing else on a
/// console with a GPU, and with the pager's windows one it writes the
/// chunks' cache lines back, which is the console's concern and not the
/// host's. It has no result (what it leaves in the register is the window's
/// address or its loop's counter).
extern "system" fn chunks_placed(mapping: *const u8) {
    // SAFETY: the map the title passed, alive for this call.
    let chunks = unsafe { physical_chunks(mapping) };
    if uma_harvest::on() {
        uma_harvest::ranges_published(&chunks);
    }
    streamed::placed(pager_windows(), &chunks);
}

/// In place of `xmem_stream_free_single_chunk_q(address, size,
/// is_physical)`: a physical chunk stops being final, then the function
/// gives it back (from then on it can be handed out again).
extern "system" fn chunk_released(address: u64, size: u64, is_physical: u64) -> u64 {
    // SAFETY: as above, three arguments.
    let initial: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { mem::transmute(RELEASE.load(Ordering::Acquire)) };
    // A byte, in the low byte of its register.
    if is_physical & 0xff != 0 {
        streamed::released(
            pager_windows(),
            address as usize,
            size as usize,
            velo_hle::streamed::Release::Chunk,
        );
    }
    initial(address, size, is_physical)
}

/// In place of `xmem_resource_map_release_q(manager, map)`: the map's
/// physical chunks that go back other than through
/// `xmem_stream_free_single_chunk_q` (under 0x801 bytes, to the tiny slab;
/// all of a map with a page count at +2) stop being final, then the
/// function releases the map.
extern "system" fn map_released(manager: usize, mapping: *const u8) -> u64 {
    // SAFETY: as above, two arguments.
    let initial: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { mem::transmute(RELEASE_MAP.load(Ordering::Acquire)) };
    // SAFETY: the map the title passed, alive for this call.
    let (entire, chunks) = unsafe {
        (
            mapping.add(2).cast::<u16>().read_unaligned() != 0,
            physical_chunks(mapping),
        )
    };
    let windows = pager_windows();
    for (address, size) in chunks {
        if address != 0 && (entire || size < 0x801) {
            streamed::released(windows, address, size, velo_hle::streamed::Release::InMap);
        }
    }
    initial(manager, mapping)
}

/// In place of one of the three functions that write the vertices of a
/// vertex-buffer editor copy (`fn(owner, ...)`): the function itself, then
/// the bytes of the vertex buffer of the copy the owner now shows are final
/// (`velo_gpu::streamed::filled`). The buffer has no resource of the API
/// (bind 9: `gbuf_wants_d3d_resource` is false), so its range is read from
/// the title's buffer object.
fn vertex_copy_filled<const N: usize>(
    holder: u64,
    number: u64,
    this_number: u64,
    inner_number: u64,
) -> u64 {
    // SAFETY: the function as it was; it takes at most four integer
    // arguments and its `rax` is passed back as it comes.
    let initial: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { mem::transmute(VERTEX_FILLS[N].load(Ordering::Acquire)) };
    let result = initial(holder, number, this_number, inner_number);
    // SAFETY: the owner the title passed, alive for this call: its current
    // copy at +32 (null if none was made), the copy's vertex buffer object
    // at +32 (null if its creation failed), which the copy keeps alive.
    let (memory, length) = unsafe {
        let duplicate = (holder as *const u8)
            .add(32)
            .cast::<usize>()
            .read_unaligned();
        let buffer = if duplicate == 0 {
            0
        } else {
            (duplicate as *const u8)
                .add(32)
                .cast::<usize>()
                .read_unaligned()
        };
        if buffer == 0 {
            (0, 0)
        } else {
            let buffer = resource_at(buffer as *const u8);
            (buffer.memory, buffer.len)
        }
    };
    streamed::filled(pager_windows(), memory, length);
    result
}

extern "system" fn vertex_copy_filled_0(
    holder: u64,
    number: u64,
    this_number: u64,
    inner_number: u64,
) -> u64 {
    vertex_copy_filled::<0>(holder, number, this_number, inner_number)
}

extern "system" fn vertex_copy_filled_1(
    holder: u64,
    number: u64,
    this_number: u64,
    inner_number: u64,
) -> u64 {
    vertex_copy_filled::<1>(holder, number, this_number, inner_number)
}

extern "system" fn vertex_copy_filled_2(
    holder: u64,
    number: u64,
    this_number: u64,
    inner_number: u64,
) -> u64 {
    vertex_copy_filled::<2>(holder, number, this_number, inner_number)
}

/// Detours the streaming pager's placement and releases of chunks in the
/// image at `base`, if it is a build we have them for: what they say makes
/// physical chunks final for the host copies (`velo_gpu::streamed`).
/// Call before the title runs.
pub fn streamed_final(blake3_hex: &str, base: usize) {
    let Some(chunks) = hooks::hooks(blake3_hex).and_then(|value| value.streamed) else {
        tracing::warn!("hook: none for this build (streamed chunks): no streamed chunk is final");
        return;
    };
    for (slot, image_offset) in
        WINDOW_GLOBALS
            .iter()
            .zip([chunks.window_a, chunks.window_size, chunks.window_b])
    {
        slot.store(base + image_offset, Ordering::Relaxed);
    }
    // The vertex copies' fills: without them a vertex copy's piece keeps
    // the bytes it had when it was made (`velo_gpu::pieces::filled`).
    let fills = [
        (
            "gbuf_vertex_copy_fill_q",
            vertex_copy_filled_0 as *const () as usize,
        ),
        (
            "gbuf_vertex_copy_fill_from_editor_q",
            vertex_copy_filled_1 as *const () as usize,
        ),
        (
            "gbuf_vertex_copy_fill_b_q",
            vertex_copy_filled_2 as *const () as usize,
        ),
    ];
    for (((name, hook), f), initial) in fills
        .into_iter()
        .zip(&chunks.vertex_copy_fills)
        .zip(&VERTEX_FILLS)
    {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; vertex copies it fills keep the bytes \
                 they were made with (streamed chunks)",
                f.rva
            ),
        }
    }
    // The releases first: a placement detoured without them would leave
    // ranges final after their release.
    let detours = [
        (
            "xmem_stream_free_single_chunk_q",
            &chunks.release,
            chunk_released as *const () as usize,
            &RELEASE,
        ),
        (
            "xmem_resource_map_release_q",
            &chunks.release_map,
            map_released as *const () as usize,
            &RELEASE_MAP,
        ),
    ];
    for (name, f, hook, initial) in detours {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; no streamed chunk is final \
                     (streamed chunks)",
                    f.rva
                );
                return;
            }
        }
    }
    let f = &chunks.place;
    // SAFETY: as above; the function is replaced for good (its entry is
    // compared first).
    match unsafe {
        velo_loader::replace(base + f.rva, f.entry, chunks_placed as *const () as usize)
    } {
        Ok(()) => tracing::debug!(
            "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} replaced (streamed chunks)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} not replaced: {e}; no \
                 streamed chunk is final (streamed chunks)",
                f.rva
            );
            return;
        }
    }
}

/// Where the title keeps what the replacements of its pager read: the
/// windows' bases and size, the prereserved window and its size (offsets
/// resolved to addresses), and the functions the readback's destination
/// calls.
static PAGER_GLOBALS: OnceLock<PagerGlobals> = OnceLock::new();

static MIP_JOB_ALLOC_ORIG: AtomicUsize = AtomicUsize::new(0);

/// Detour around `0x20CF700(free_bytes)` when `VELO_STREAM_POOL_12G=1`: clamps
/// free bytes so `[job + 0x24]` never exceeds `0x7FFF` 64 KiB pages and
/// `0x43C513D` (`shl eax, 0x10; movsxd rcx, eax`) can never overflow `i32`.
extern "system" fn mip_job_alloc_clamped(free_bytes: u64, rdx: u64, r8: u64, r9: u64) -> usize {
    let arg0 = if pager::stream_pool_unlock_applied() {
        pager::clamp_mip_job_free_bytes(free_bytes as i64)
    } else {
        free_bytes
    };
    // SAFETY: trampoline installed by `velo_loader::detour` before the title runs; forwards rdx/r8/r9 intact.
    let initial: extern "system" fn(u64, u64, u64, u64) -> usize =
        unsafe { mem::transmute(MIP_JOB_ALLOC_ORIG.load(Ordering::Acquire)) };
    initial(arg0, rdx, r8, r9)
}

struct PagerGlobals {
    window_a: usize,
    window_size: usize,
    window_b: usize,
    prereserved: usize,
    prereserved_size: usize,
    readback: ReadbackCalls,
    base: usize,
}

fn pager_globals() -> &'static PagerGlobals {
    PAGER_GLOBALS
        .get()
        .expect("set before the replacements are placed")
}

/// In place of `xmem_pager_init(window_size, pool_size)`: the arena of the
/// layer's allocator, of the window's size (the prereserved window's, which
/// overrides the argument as in the title's code), in the title's window's
/// address range (XMem flags 0x21: from 4 GiB to 2^40), published as both
/// windows; no pool, no pool view, no queue. Beside it, by the same call,
/// the range of the pieces' addresses (`velo_gpu::pieces`), of the
/// same size: reserved, never backed. 0 if the windows are set already, or
/// the arena cannot be reserved (said).
extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let pager_globals_result = pager_globals();
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |location: usize| unsafe { (location as *const u64).read_volatile() };
    if read(pager_globals_result.window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (
        read(pager_globals_result.prereserved),
        read(pager_globals_result.prereserved_size),
    );
    let size = if pre != 0 && pre_size != 0 {
        pre_size
    } else {
        window_size
    } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let arena = XMemVirtualAlloc(ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        pager::not_reserved(size);
        return 0;
    }
    pager::output_requested(settings::effective_resolution());
    pager::open(arena as usize, size);
    let pieces = XMemVirtualAlloc(ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if pieces.is_null() {
        pieces::not_reserved(size);
    } else {
        pieces::open(pieces as usize, size);
    }
    // SAFETY: the title's globals, as above; no title thread reads them
    // before the init returns.
    unsafe {
        (pager_globals_result.window_size as *mut u64).write_volatile(size as u64);
        (pager_globals_result.window_b as *mut u64).write_volatile(arena as u64);
        (pager_globals_result.window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`.
extern "system" fn pager_alloc_map(_cmds: usize, mapping: *mut u8) -> u64 {
    // SAFETY: the title's resource map, alive for the call.
    u64::from(unsafe { pager::alloc_map(mapping) })
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`.
extern "system" fn pager_free_map(_cmds: usize, mapping: *mut u8) {
    // SAFETY: as above.
    unsafe { pager::free_map(mapping) }
}

/// In place of `xmem_pager_span_encode(address, size)`: no span of pool
/// pages, so every read names its destination by address.
extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// In place of `xmem_readback_item_alloc_dest_q(item)` (0x1409799E0, read
/// in its disassembly): it sizes the item and says where the CPU reads the
/// texture, as the title's does with three differences. The copy into a
/// block of the general heap is made whenever `tex_readback_copy_wanted_q`
/// says so (the title's test that window A is not window B is gone: the
/// card's memory is apart from the processor's here, always); the
/// texture's address is taken as it is (the title moves one in window B
/// into window A; the allocator's arena is both windows); and an item over
/// a texture the card writes reads a block of the layer's (below).
///
/// The item (`title_tex_readback_item`): +8 its descriptor (width +8, height
/// +0xA, depth +0xC, dimension +0xE, format +0xF), +0x18 the CPU's source,
/// +0x24 the size, +0x30 the texture, +0x38 the getter, +0x40 the mip
/// (eight bytes copied), +0x48 the kind, +0x50 the copy's destination,
/// +0x58 the row pitch. The texture (`title_gpu_resource`): +8 the count,
/// +0xC the stride (low 12 bits), +0xE the bind flags, +0x10 the memory
/// flags, +0x18 the memory, +0x20 the resource, +0x30 the attribute list,
/// +0x38 its descriptor, whose byte +0xC (+0x44) holds the flags.
extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let pager_globals_result = pager_globals();
    let calls = &pager_globals_result.readback;
    let location = |image_offset: usize| pager_globals_result.base + image_offset;
    // SAFETY: the title's functions at their offsets in this build, with
    // the signatures read in their disassembly.
    let (substitute, blocks, bit_pattern, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            mem::transmute::<usize, extern "system" fn(u32) -> u32>(location(calls.substitute)),
            mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(location(
                calls.blocks,
            )),
            mem::transmute::<usize, extern "system" fn(u32) -> u32>(location(calls.bits)),
            mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(location(calls.getter)),
            mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(location(calls.set_getter)),
            mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(location(
                calls.copy_wanted,
            )),
            mem::transmute::<usize, extern "system" fn(u64) -> u64>(location(calls.new16)),
            mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(location(calls.plain_size)),
        )
    };
    // SAFETY: the item the title passed and its texture, alive for the call,
    // at the offsets above.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        // Block-compressed formats (BC1 to BC5, BC6H and BC7, and 121 to 124):
        // a row of blocks is four rows of pixels.
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(
            u32::from(item.add(8).cast::<u16>().read_unaligned()),
            format,
            0,
        );
        let height = blocks(
            u32::from(item.add(0xA).cast::<u16>().read_unaligned()),
            format,
            0,
        );
        // Bits times width, in bytes (per row of blocks for a compressed
        // format), on 256 bytes, at least 256.
        let table_row = (bit_pattern(format).wrapping_mul(width) >> ((shift ^ 3) & 31))
            .wrapping_add(0xFF)
            & 0xFFFF_FF00;
        let pitch = if table_row >= 0x101 { table_row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth = if item.add(0xE).read() == 3 {
            u32::from(item.add(0xC).cast::<u16>().read_unaligned())
        } else {
            1
        };
        item.add(0x24)
            .cast::<u32>()
            .write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        // A texture the card writes: the console's reader read its memory
        // in place, through a layout of the texture's. Here the item reads
        // a block of the layer's holding the item's level, rows in order at
        // the item's pitch (`crate::copyback::item_block`), through the
        // layout of the item's description (its level the first) in the
        // plain layout: swizzle mode (byte 8) 0 and flags byte 0xC without
        // 0x10, which would force a tiled mode (`tex_desc_to_d3d_desc`).
        let resource = texture.add(0x20).cast::<usize>().read_unaligned();
        if copyback::card_written(resource) {
            let mut block = [0u64; 4];
            let cast_result = block.as_mut_ptr().cast::<u8>();
            ptr::copy_nonoverlapping(item.add(8).cast_const(), cast_result, 14);
            cast_result.add(8).write(0);
            cast_result
                .add(0xC)
                .write(cast_result.add(0xC).read() & !0x10);
            cast_result.add(0xE).write(texture.add(0x10).read() & 3);
            cast_result
                .add(0x18)
                .cast::<u32>()
                .write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
            cast_result.add(0x1C).write(item.add(0x48).read());
            let layout = getter(cast_result);
            set_getter(item, layout);
            return copyback::item_block(item as usize, resource, layout);
        }
        // The getter's block: the texture's descriptor (its first 14
        // bytes), the memory flags' low two bits, the item's mip (eight
        // bytes), the bind flags, the kind. The title leaves byte 15 and
        // the last three as its stack held them; here they are 0.
        let mut block = [0u64; 4];
        let cast_result = block.as_mut_ptr().cast::<u8>();
        cast_result
            .cast::<u64>()
            .write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        cast_result
            .add(6)
            .cast::<u64>()
            .write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        cast_result.add(0xE).write(texture.add(0x10).read() & 3);
        cast_result
            .add(0x10)
            .cast::<u64>()
            .write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        cast_result
            .add(0x18)
            .cast::<u32>()
            .write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        cast_result.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(cast_result));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            // The resource's GPU address (its vtable's +88).
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 =
                mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let raw_bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(
            texture.add(0x30).cast::<usize>().read_unaligned(),
            texture.add(0x44).read(),
        ) != 0
        {
            memory = new16(u64::from(raw_bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if raw_bytes != 0 {
            raw_bytes
        } else {
            plain_size(item.add(8))
        };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

/// Replaces the streaming pager's entry points in the image at `base` with
/// the layer's allocator (`velo_gpu::pager`). All or none: every entry
/// is compared before the first is written. The layer serves streamed
/// memory only through the allocator, so a build with no table, or an
/// image whose entries are not the code the table names, is an error that
/// stops the run. Call before the title runs, and before
/// [`streamed_final`], which follows it.
/// `budget`: the pool budget the launch asked for in the title's place, in
/// bytes (`velo_gpu::pager`, `lower_budget`).
pub fn stream_pager(blake3_hex: &str, base: usize, allowance: Option<u64>) -> Result<(), String> {
    let Some(p) = hooks::hooks(blake3_hex).and_then(|value| value.stream_pager) else {
        return Err("no table of the streaming pager's entry points for this build (stream pager): the layer serves \
                    streamed memory only through its allocator in the pager's place"
            .into());
    };
    let replacements = [
        ("xmem_pager_init", p.init, pager_init as *const () as usize),
        (
            "xmem_pager_alloc_resource_map",
            p.alloc_map,
            pager_alloc_map as *const () as usize,
        ),
        (
            "xmem_pager_free_resource_map",
            p.free_map,
            pager_free_map as *const () as usize,
        ),
        (
            "xmem_pager_span_encode",
            p.span_encode,
            pager_span_encode as *const () as usize,
        ),
        (
            "xmem_readback_item_alloc_dest_q",
            p.readback_dest,
            readback_dest as *const () as usize,
        ),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (stream pager): the layer serves streamed memory \
             only through its allocator in the pager's place",
            f.rva
        ));
    }
    let _ = PAGER_GLOBALS.set(PagerGlobals {
        window_a: base + p.window_a,
        window_size: base + p.window_size,
        window_b: base + p.window_b,
        prereserved: base + p.prereserved,
        prereserved_size: base + p.prereserved_size,
        readback: p.readback_calls,
        base,
    });
    pager::install(
        Title {
            lock: base + p.lock,
            lock_fn: base + p.lock_fn,
            unlock_fn: base + p.unlock_fn,
            used: base + p.used,
            budget: base + p.budget,
            starved: base + p.starved,
            peak: base + p.peak,
            categories: base + p.categories,
            pause: base + p.pause,
        },
        dstorage::destination_in_flight,
        allowance,
    );
    for (name, f, hook) in replacements {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, its entries compared above, and no title code runs yet.
        match unsafe { velo_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (stream pager)", f.rva),
            // With some replaced and not all, hand-outs and releases would
            // go to two allocators.
            Err(this_error) => panic!(
                "{name} at title+{:#x} not replaced after its entry was compared: {this_error}; the pager would be \
                              half replaced",
                f.rva
            ),
        }
    }
    if pager::stream_pool_12g_enabled() {
        let f = p.mip_job_alloc;
        // SAFETY: image is mapped at `base`; entry bytes verified against the target title image.
        let matches =
            unsafe { slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } == f.entry;
        if !matches {
            tracing::error!(
                rva = format_args!("{:#x}", f.rva),
                "hook: 0x20CF700 entry bytes mismatch; refusing VELO_STREAM_POOL_12G unlock"
            );
            pager::set_mip_job_clamp_installed(false);
        } else {
            // SAFETY: exact image hash and entry bytes verified above, no title code runs yet.
            match unsafe {
                velo_loader::detour(
                    base + f.rva,
                    f.entry,
                    f.rip_relative,
                    mip_job_alloc_clamped as *const () as usize,
                    &MIP_JOB_ALLOC_ORIG,
                )
            } {
                Ok(()) => {
                    pager::set_mip_job_clamp_installed(true);
                    tracing::info!(
                        "hook: mip_job_alloc at title+{:#x} detoured with mandatory 0x7FFF free-page clamp (VELO_STREAM_POOL_12G=1)",
                        f.rva
                    );
                }
                Err(e) => {
                    tracing::error!(
                        "hook: mip_job_alloc at title+{:#x} detour failed ({e}); refusing VELO_STREAM_POOL_12G unlock",
                        f.rva
                    );
                    pager::set_mip_job_clamp_installed(false);
                }
            }
        }
    }
    Ok(())
}

/// The title's function that calls a render phase, as it was; the offset
/// of the phase's number in its record; and for each number the names of
/// its zone on the card's rows and of its zone on the recording thread.
static PHASE_INVOKE: AtomicUsize = AtomicUsize::new(0);
static PHASE_ID: AtomicUsize = AtomicUsize::new(0);
static PHASE_NAMES: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();

/// In place of the title's call of a render phase: the same call, with the
/// phase named to the layer for as long as it records
/// (`velo_hle::cardzones::title_records`), and a zone on this thread.
extern "system" fn phase_invoke(phase: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let initial: extern "system" fn(usize) -> u64 =
        unsafe { mem::transmute(PHASE_INVOKE.load(Ordering::Acquire)) };
    // SAFETY: the title's record of the phase, which it is about to read.
    let unaligned =
        unsafe { ((phase + PHASE_ID.load(Ordering::Relaxed)) as *const u32).read_unaligned() };
    let names = PHASE_NAMES
        .get()
        .and_then(|names| names.get(unaligned as usize))
        .copied();
    let _zone = Zone::named(names.map_or("title records a phase", |this_names| this_names.1));
    let earlier = cardzones::title_records(names.map(|name| name.0));
    let result = initial(phase);
    cardzones::title_records(earlier);
    result
}

/// In a build that is a profiler's client: detours the title's call of a
/// render phase in the image at `base`, if it is a build we have it for,
/// so the zones of the card's time are grouped by the phase whose work
/// they are. Call before the title runs.
pub fn render_phases(blake3_hex: &str, base: usize) {
    if !velo_tracy::ON {
        return;
    }
    const WITHOUT: &str = "the zones of the card's time are not grouped by the title's phases";
    let Some(phases) = hooks::hooks(blake3_hex).and_then(|value| value.render_phases) else {
        tracing::warn!("hook: none for this build (render phases): {WITHOUT}");
        return;
    };
    PHASE_ID.store(phases.id, Ordering::Relaxed);
    let _ = PHASE_NAMES.set(
        (0..256u32)
            .map(|index| -> (&'static str, &'static str) {
                let contents = match phases.names.iter().find(|(n, _)| *n == index) {
                    Some((_, name)) => format!("phase {index}: {name}"),
                    None => format!("phase {index}"),
                };
                let recorded = format!("title records {contents}");
                (
                    Box::leak(contents.into_boxed_str()),
                    Box::leak(recorded.into_boxed_str()),
                )
            })
            .collect(),
    );
    let f = phases.invoke;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            phase_invoke as *const () as usize,
            &PHASE_INVOKE,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: frame_render_phase_invoke at title+{:#x} (render phases)",
            f.rva
        ),
        Err(e) => tracing::warn!(
            "hook: frame_render_phase_invoke at title+{:#x} not placed: {e}; {WITHOUT} (render phases)",
            f.rva
        ),
    }
}

/// `frame_render_phases_create` as it was.
static PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_render_phases_create()`: the function, which ends
/// with the title's own wait for all its pipeline jobs, then the layer's
/// wait for the host pipelines of what it created
/// (`velo_gpu::pipeline`, `make::wait_until_all_made`).
extern "system" fn phases_created() -> u64 {
    // SAFETY: the function as it was; it takes no argument.
    let initial: extern "system" fn() -> u64 =
        unsafe { mem::transmute(PHASES_CREATE.load(Ordering::Acquire)) };
    let result = initial();
    d3d12x::wait_until_all_made();
    result
}

/// Detours the routine that builds the title's render phases in the image
/// at `base`, if it is a build we have it for: the title then waits there
/// for the host pipelines too, and its world does not start before they
/// are made. Call before the title runs.
pub fn render_phases_create(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a first run's world starts while its pipelines are still being made";
    let Some(f) = hooks::hooks(blake3_hex).and_then(|value| value.render_phases_create) else {
        tracing::warn!("hook: none for this build (frame_render_phases_create): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            phases_created as *const () as usize,
            &PHASES_CREATE,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: frame_render_phases_create at title+{:#x} (held until every pipeline is made)",
            f.rva
        ),
        Err(e) => tracing::warn!(
            "hook: frame_render_phases_create at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
}

static PHASE_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SUBRENDER_TASK: AtomicUsize = AtomicUsize::new(0);

extern "system" fn phase_subrender_task(task: usize, gctx: usize, async_context: usize) -> u64 {
    let initial: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { mem::transmute(ORIG_SUBRENDER_TASK.load(Ordering::Acquire)) };
    flight::note_subrender_task();
    if !phase::enabled() {
        return initial(task, gctx, async_context);
    }
    let t0 = phase::now_us();
    let marker = if task != 0 {
        let base = PHASE_BASE.load(Ordering::Relaxed);
        let phase_obj = unsafe { *(task as *const usize) };
        if phase_obj != 0 {
            let phase_id = unsafe { *((phase_obj + 0x1c) as *const u32) } as usize;
            let fn_image_offset =
                unsafe { *((phase_obj + 0x08) as *const usize) }.wrapping_sub(base);
            ((phase_id & 0xFFFF) << 40) | (fn_image_offset & 0xFF_FFFF_FFFF)
        } else {
            0
        }
    } else {
        0
    };
    let orig_result = initial(task, gctx, async_context);
    let t1 = phase::now_us();
    static NEXT_W: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static MY_W: u64 = NEXT_W.fetch_add(1, Ordering::Relaxed);
    }
    let thread_id = MY_W.with(|&identifier| identifier);
    phase::subrender_task(thread_id, t0, t1, marker);
    orig_result
}

static SYSDEP_BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_SYSDEP_WAKE: AtomicUsize = AtomicUsize::new(0);
static SYSDEP_FUTEX_READY: AtomicBool = AtomicBool::new(false);
const SYSDEP_WAIT_TIMEOUT_MS: u32 = 50;

#[link(name = "api-ms-win-core-synch-l1-2-0", kind = "raw-dylib")]
unsafe extern "system" {
    fn WaitOnAddress(
        address: *const std::ffi::c_void,
        compare_address: *const std::ffi::c_void,
        address_size: usize,
        dw_milliseconds: u32,
    ) -> i32;
    fn WakeByAddressSingle(address: *const std::ffi::c_void);
}

fn job_futex_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("VELO_JOB_FUTEX")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "false" | "off" | "no")
        )
    })
}

mod worker_events {
    use super::{AtomicU32, AtomicU64, AtomicUsize, SYSDEP_WAIT_TIMEOUT_MS};
    use std::env;
    use std::io;
    use std::ptr;
    use std::sync::Once;
    use std::sync::atomic::AtomicU8;
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    pub(super) const DEFAULT_HYBRID_SPIN_ITERS: u32 = 128;
    const MAX_HYBRID_SPIN_ITERS: u32 = 65_536;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[repr(u8)]
    pub(super) enum WaitMode {
        Address = 0,
        Event = 1,
        Hybrid = 2,
    }

    impl WaitMode {
        #[inline]
        fn from_raw(raw_value: u8) -> Self {
            match raw_value {
                1 => Self::Event,
                2 => Self::Hybrid,
                _ => Self::Address,
            }
        }
    }

    static MODE: AtomicU8 = AtomicU8::new(WaitMode::Address as u8);
    static HYBRID_SPIN_ITERS: AtomicU32 = AtomicU32::new(DEFAULT_HYBRID_SPIN_ITERS);
    static RECORDS: [Record; 256] = [const { Record::new() }; 256];
    static WAIT_ERRORS: AtomicU64 = AtomicU64::new(0);
    static SIGNAL_ERRORS: AtomicU64 = AtomicU64::new(0);

    #[repr(align(64))]
    struct Record {
        key: AtomicUsize,
        handle: AtomicUsize,
        ticket: AtomicU64,
        generation: AtomicU64,
    }

    impl Record {
        const fn new() -> Self {
            Self {
                key: AtomicUsize::new(0),
                handle: AtomicUsize::new(0),
                ticket: AtomicU64::new(0),
                generation: AtomicU64::new(0),
            }
        }

        fn handle(&self) -> HANDLE {
            self.handle.load(Relaxed) as HANDLE
        }

        // Only the worker owning this slot advances its generation.
        fn next_nonzero(&self) -> u64 {
            let t = self.generation.load(Relaxed).wrapping_add(1).max(1);
            self.generation.store(t, Relaxed);
            t
        }
    }

    fn requested(contents: Option<&str>, known: bool, futex: bool, linked: bool) -> WaitMode {
        let value = contents.unwrap_or_default().trim();
        let desired = if value.eq_ignore_ascii_case("0")
            || value.eq_ignore_ascii_case("off")
            || value.eq_ignore_ascii_case("false")
            || value.eq_ignore_ascii_case("no")
            || value.eq_ignore_ascii_case("address")
            || value.eq_ignore_ascii_case("futex")
            || value.eq_ignore_ascii_case("default")
        {
            return WaitMode::Address;
        } else if value.is_empty()
            || value.eq_ignore_ascii_case("event")
            || value.eq_ignore_ascii_case("1")
            || value.eq_ignore_ascii_case("on")
            || value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("yes")
        {
            Some(WaitMode::Event)
        } else if value.eq_ignore_ascii_case("hybrid") {
            Some(WaitMode::Hybrid)
        } else {
            None
        };
        let reason = match desired {
            Some(_) if !known => "unverified image",
            Some(_) if !futex => "job futex disabled",
            Some(_) if !linked => "linked recheck disabled",
            Some(chosen_mode) => return chosen_mode,
            None => "unknown mode",
        };
        tracing::warn!(
            value = if value.is_empty() {
                "event (default)"
            } else {
                value
            },
            reason,
            "VELO_SYSDEP_WAIT_MODE: falling back to address waits"
        );
        WaitMode::Address
    }

    fn parse_spin_iters(contents: Option<&str>) -> u32 {
        let Some(raw_value) = contents else {
            return DEFAULT_HYBRID_SPIN_ITERS;
        };
        let value = raw_value.trim();
        if value.is_empty() {
            return DEFAULT_HYBRID_SPIN_ITERS;
        }
        match value.parse::<u32>() {
            Ok(n) if n > MAX_HYBRID_SPIN_ITERS => {
                tracing::warn!(
                    value,
                    max = MAX_HYBRID_SPIN_ITERS,
                    "VELO_SYSDEP_SPIN_ITERS exceeds cap, clamping"
                );
                MAX_HYBRID_SPIN_ITERS
            }
            Ok(n) => n,
            Err(_) => {
                tracing::warn!(
                    value,
                    default = DEFAULT_HYBRID_SPIN_ITERS,
                    "VELO_SYSDEP_SPIN_ITERS invalid, using default"
                );
                DEFAULT_HYBRID_SPIN_ITERS
            }
        }
    }

    fn prepare(
        records: &[Record],
        mut create: impl FnMut() -> HANDLE,
        close: impl Fn(HANDLE),
    ) -> bool {
        for (index, record) in records.iter().enumerate() {
            let raw_handle = create();
            if raw_handle.is_null() {
                let error = io::Error::last_os_error();
                for prior in &records[..index] {
                    close(prior.handle.swap(0, Relaxed) as HANDLE);
                }
                tracing::warn!(%error, "CreateEventW failed, using address waits");
                return false;
            }
            record.handle.store(raw_handle as usize, Relaxed);
        }
        true
    }

    fn create_event() -> HANDLE {
        unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) }
    }

    pub(super) fn init(known: bool) {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let desired = requested(
                env::var("VELO_SYSDEP_WAIT_MODE").ok().as_deref(),
                known,
                super::job_futex_enabled(),
                crate::thread_policy::linked_recheck_enabled(),
            );
            if desired != WaitMode::Address
                && prepare(&RECORDS, create_event, |raw_handle| unsafe {
                    CloseHandle(raw_handle);
                })
            {
                let spin_iters = if desired == WaitMode::Hybrid {
                    let iters =
                        parse_spin_iters(env::var("VELO_SYSDEP_SPIN_ITERS").ok().as_deref());
                    HYBRID_SPIN_ITERS.store(iters, Relaxed);
                    iters
                } else {
                    0
                };
                // Published handles, spin budget, and keys stay valid even for a delayed sender.
                MODE.store(desired as u8, Release);
                match desired {
                    WaitMode::Event => tracing::info!("SysDependency event waits enabled"),
                    WaitMode::Hybrid => tracing::info!(
                        spin_iters,
                        "SysDependency hybrid spin-before-event waits enabled"
                    ),
                    WaitMode::Address => unreachable!(),
                }
            }
        });
    }

    #[inline]
    pub(super) fn mode() -> WaitMode {
        WaitMode::from_raw(MODE.load(Acquire))
    }

    #[inline]
    pub(super) fn active() -> bool {
        mode() != WaitMode::Address
    }

    #[inline]
    pub(super) fn hybrid_spin_iters() -> u32 {
        HYBRID_SPIN_ITERS.load(Relaxed)
    }

    fn lookup(records: &[Record], slot: usize, insert: bool) -> Option<&Record> {
        if slot == 0 {
            return None;
        }
        let bit_mask = records.len() - 1;
        let begin = (slot >> 6) & bit_mask;
        for index in 0..records.len() {
            let record = &records[(begin + index) & bit_mask];
            match record.key.load(SeqCst) {
                0 if !insert => return None,
                0 => match record.key.compare_exchange(0, slot, SeqCst, Relaxed) {
                    Ok(_) => return Some(record),
                    Err(lookup_key) if lookup_key == slot => return Some(record),
                    _ => {}
                },
                lookup_key if lookup_key == slot => return Some(record),
                _ => {}
            }
        }
        None
    }

    fn signal(record: &Record, atomic_u32: &AtomicU32, set: impl FnOnce(HANDLE) -> i32) -> bool {
        let load_result = record.ticket.load(SeqCst);
        if load_result != 0
            && atomic_u32.load(SeqCst) == 1
            && record
                .ticket
                .compare_exchange(load_result, 0, SeqCst, Relaxed)
                .is_ok()
        {
            if set(record.handle()) == 0 {
                let errors = SIGNAL_ERRORS.fetch_add(1, Relaxed) + 1;
                tracing::error!(errors, "SysDependency SetEvent failed");
                return false;
            }
            return true;
        }
        false
    }

    // Only the winner of the awake CAS may notify. A registered worker
    // without an armed ticket (e.g. spinning in hybrid mode) observes the
    // claim before entering the kernel, so both sides skip kernel syscalls.
    pub(super) fn notify_claim(slot: usize, atomic_u32: &AtomicU32) -> bool {
        if active()
            && let Some(r) = lookup(&RECORDS, slot, false)
        {
            return signal(r, atomic_u32, |raw_handle| unsafe { SetEvent(raw_handle) });
        }
        unsafe { super::WakeByAddressSingle(atomic_u32.as_ptr().cast()) };
        true
    }

    pub(super) unsafe fn park_if_registered(slot: usize, atomic_u32: &AtomicU32) -> bool {
        let current = mode();
        if current == WaitMode::Address {
            return false;
        }
        let Some(r) = lookup(&RECORDS, slot, true) else {
            return false;
        };
        let spin_iters = if current == WaitMode::Hybrid {
            hybrid_spin_iters()
        } else {
            0
        };
        unsafe {
            event_park(slot, atomic_u32, r, spin_iters, |raw_handle, millis| {
                WaitForSingleObject(raw_handle, millis)
            })
        };
        true
    }

    unsafe fn event_park(
        slot: usize,
        atomic_u32: &AtomicU32,
        record: &Record,
        spin_iters: u32,
        wait: impl FnMut(HANDLE, u32) -> u32,
    ) {
        unsafe {
            event_park_with_pause(
                slot,
                atomic_u32,
                record,
                spin_iters,
                core::hint::spin_loop,
                wait,
            )
        };
    }

    unsafe fn event_park_with_pause(
        slot: usize,
        atomic_u32: &AtomicU32,
        record: &Record,
        spin_iters: u32,
        mut pause: impl FnMut(),
        mut wait: impl FnMut(HANDLE, u32) -> u32,
    ) {
        // Hybrid fast path: briefly poll `awake` in user space while `r.ticket`
        // remains 0. A producer claiming `a` during this window sees `ticket == 0`
        // and skips `SetEvent` completely (zero syscalls on both sides, zero
        // writes to `Record`). Any claim racing with spin -> park is caught by
        // the `SeqCst` ticket/awake Dekker handshake below.
        if atomic_u32.load(Acquire) != 0 {
            return;
        }
        for _ in 0..spin_iters {
            pause();
            if atomic_u32.load(Acquire) != 0 {
                return;
            }
        }

        let mut finish: Option<Instant> = None;
        loop {
            // The ticket store and predicate load must be ordered against
            // the producer's claim and ticket load on separate words.
            record.ticket.store(record.next_nonzero(), SeqCst);
            if atomic_u32.load(SeqCst) != 0 {
                record.ticket.store(0, SeqCst);
                return;
            }
            if unsafe { crate::thread_policy::linked_job_waiting(slot) } {
                atomic_u32.store(1, SeqCst);
                record.ticket.store(0, SeqCst);
                crate::thread_policy::note_linked_recheck_hit();
                return;
            }
            if atomic_u32.load(SeqCst) != 0 {
                record.ticket.store(0, SeqCst);
                return;
            }
            let current_time = Instant::now();
            let deadline = *finish.get_or_insert_with(|| {
                current_time + Duration::from_millis(SYSDEP_WAIT_TIMEOUT_MS.into())
            });
            let left = deadline
                .saturating_duration_since(current_time)
                .as_nanos()
                .div_ceil(1_000_000) as u32;
            let rc = if left == 0 {
                WAIT_TIMEOUT
            } else {
                wait(record.handle(), left)
            };
            record.ticket.store(0, SeqCst);
            if atomic_u32.load(SeqCst) != 0 {
                return;
            }
            if rc == WAIT_OBJECT_0 {
                // A late sender left a token from an earlier park.
                continue;
            }
            if rc != WAIT_TIMEOUT {
                let errors = WAIT_ERRORS.fetch_add(1, Relaxed) + 1;
                tracing::error!(errors, rc, "SysDependency event wait failed");
            }
            return;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::thread_policy::sysdep_fake::Worker;

        #[test]
        fn event_requires_verified_futex_and_linked_recheck() {
            for raw_value in [
                Some("0"),
                Some("off"),
                Some("OFF"),
                Some("false"),
                Some("no"),
                Some("address"),
                Some("ADDRESS"),
                Some("futex"),
                Some(" futex "),
                Some("default"),
                Some("DEFAULT"),
                Some("unknown"),
            ] {
                assert_eq!(
                    requested(raw_value, true, true, true),
                    WaitMode::Address,
                    "{raw_value:?}"
                );
            }
            for raw_value in [
                None,
                Some(""),
                Some("  "),
                Some("event"),
                Some(" EVENT "),
                Some("1"),
                Some("on"),
            ] {
                for flag_bits in 0..8 {
                    let expect = if flag_bits == 7 {
                        WaitMode::Event
                    } else {
                        WaitMode::Address
                    };
                    assert_eq!(
                        requested(
                            raw_value,
                            flag_bits & 1 != 0,
                            flag_bits & 2 != 0,
                            flag_bits & 4 != 0
                        ),
                        expect,
                        "{raw_value:?} flags={flag_bits}"
                    );
                }
            }
            for raw_value in [Some("hybrid"), Some(" HYBRID ")] {
                for flag_bits in 0..8 {
                    let expect = if flag_bits == 7 {
                        WaitMode::Hybrid
                    } else {
                        WaitMode::Address
                    };
                    assert_eq!(
                        requested(
                            raw_value,
                            flag_bits & 1 != 0,
                            flag_bits & 2 != 0,
                            flag_bits & 4 != 0
                        ),
                        expect,
                        "{raw_value:?} flags={flag_bits}"
                    );
                }
            }
        }

        #[test]
        fn parse_hybrid_spin_iters_defaults_clamps_and_rejects_invalid() {
            assert_eq!(parse_spin_iters(None), DEFAULT_HYBRID_SPIN_ITERS);
            assert_eq!(parse_spin_iters(Some("")), DEFAULT_HYBRID_SPIN_ITERS);
            assert_eq!(parse_spin_iters(Some("   ")), DEFAULT_HYBRID_SPIN_ITERS);
            assert_eq!(parse_spin_iters(Some("0")), 0);
            assert_eq!(parse_spin_iters(Some(" 64 ")), 64);
            assert_eq!(parse_spin_iters(Some("256")), 256);
            assert_eq!(parse_spin_iters(Some("65536")), MAX_HYBRID_SPIN_ITERS);
            assert_eq!(parse_spin_iters(Some("999999")), MAX_HYBRID_SPIN_ITERS);
            assert_eq!(parse_spin_iters(Some("-1")), DEFAULT_HYBRID_SPIN_ITERS);
            assert_eq!(parse_spin_iters(Some("abc")), DEFAULT_HYBRID_SPIN_ITERS);
        }

        #[test]
        fn collision_wrap_reuse_and_capacity() {
            let table = [const { Record::new() }; 2];
            assert!(lookup(&table, 0, true).is_none());
            assert!(lookup(&table, 64, false).is_none());
            for (slot, index) in [(64, 1), (192, 0), (64, 1)] {
                assert!(std::ptr::eq(
                    lookup(&table, slot, true).unwrap(),
                    &table[index]
                ));
                assert!(std::ptr::eq(
                    lookup(&table, slot, false).unwrap(),
                    &table[index]
                ));
            }
            assert!(lookup(&table, 320, true).is_none());
            assert!(lookup(&table, 320, false).is_none());
            table[1].generation.store(u64::MAX, Relaxed);
            assert_eq!(table[1].next_nonzero(), 1);
        }

        #[test]
        fn failed_creation_only_closes_unpublished_handles() {
            let table = [const { Record::new() }; 4];
            let mut n = 0;
            let closed = std::cell::RefCell::new(vec![]);
            assert!(!prepare(
                &table,
                || {
                    n += 1;
                    if n == 3 {
                        std::ptr::null_mut()
                    } else {
                        n as HANDLE
                    }
                },
                |h| closed.borrow_mut().push(h as usize)
            ));
            assert_eq!(*closed.borrow(), [1, 2]);
            assert!(table.iter().all(|this_table| this_table.handle().is_null()));
        }

        #[test]
        fn stale_token_rearms_and_timeout_preserves_concurrent_claim() {
            let worker_thread = Worker::of(None);
            let record = Record::new();
            let atomic_u32 = AtomicU32::new(0);
            let mut first = 0;
            let mut calls = 0;
            unsafe {
                event_park(worker_thread.at(), &atomic_u32, &record, 0, |_, millis| {
                    calls += 1;
                    assert!((1..=50).contains(&millis));
                    let load_result = record.ticket.load(SeqCst);
                    assert_ne!(load_result, 0);
                    if calls == 1 {
                        first = load_result;
                        return WAIT_OBJECT_0;
                    }
                    assert_ne!(first, load_result);
                    atomic_u32.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
                    WAIT_TIMEOUT
                });
            }
            assert_eq!(calls, 2);
            assert_eq!(atomic_u32.load(SeqCst), 1);
            assert_eq!(record.ticket.load(SeqCst), 0);
            unsafe {
                event_park(
                    worker_thread.at(),
                    &atomic_u32,
                    &record,
                    0,
                    |_, _| unreachable!(),
                )
            };
            assert!(!signal(&record, &atomic_u32, |_| unreachable!()));
        }

        #[test]
        fn failed_calls_disarm_without_fabricating_claims() {
            let record = Record::new();
            let atomic_u32 = AtomicU32::new(0);
            let worker_thread = Worker::of(None);
            let earlier = WAIT_ERRORS.load(Relaxed);
            unsafe { event_park(worker_thread.at(), &atomic_u32, &record, 0, |_, _| u32::MAX) };
            assert!(WAIT_ERRORS.load(Relaxed) > earlier);
            assert_eq!(atomic_u32.load(SeqCst), 0);
            assert_eq!(record.ticket.load(SeqCst), 0);
            record.ticket.store(42, SeqCst);
            atomic_u32.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
            let earlier = SIGNAL_ERRORS.load(Relaxed);
            assert!(!signal(&record, &atomic_u32, |_| 0));
            assert!(SIGNAL_ERRORS.load(Relaxed) > earlier);
            assert_eq!(record.ticket.load(SeqCst), 0);
            assert_eq!(atomic_u32.load(SeqCst), 1);
        }

        #[test]
        fn real_auto_reset_token_and_single_deadline() {
            let record = Record::new();
            let atomic_u32 = AtomicU32::new(0);
            let worker_thread = Worker::of(None);
            let raw_handle = create_event();
            assert!(!raw_handle.is_null());
            record.handle.store(raw_handle as usize, Relaxed);
            let mut calls = 0;
            let begin = Instant::now();
            unsafe {
                assert_ne!(SetEvent(raw_handle), 0);
                event_park(worker_thread.at(), &atomic_u32, &record, 0, |h, millis| {
                    calls += 1;
                    WaitForSingleObject(h, millis)
                });
                assert_eq!(calls, 2);
                assert!(begin.elapsed() >= Duration::from_millis(35));
                assert_eq!(atomic_u32.load(SeqCst), 0);
                std::thread::scope(|scope| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let (r, a) = (&record, &atomic_u32);
                    scope.spawn(move || {
                        rx.recv_timeout(Duration::from_secs(2)).unwrap();
                        a.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
                        assert!(signal(r, a, |h| SetEvent(h)));
                        assert!(!signal(r, a, |_| unreachable!()));
                    });
                    event_park(worker_thread.at(), a, r, 0, |h, millis| {
                        tx.send(()).unwrap();
                        let rc = WaitForSingleObject(h, millis);
                        assert_eq!(rc, WAIT_OBJECT_0);
                        rc
                    });
                });
                assert_eq!(atomic_u32.load(SeqCst), 1);
                assert_eq!(WaitForSingleObject(raw_handle, 0), WAIT_TIMEOUT);
                CloseHandle(raw_handle);
            }
        }

        #[test]
        fn hybrid_single_waiter_wakes_during_spin_without_kernel_calls() {
            // Mid-spin wake AND final-iteration boundary wake must both avoid
            // SetEvent and WaitForSingleObject completely.
            for (allowance, wake_at) in [(128u32, 17u32), (32u32, 32u32)] {
                let worker_thread = Worker::of(None);
                let record = Record::new();
                let atomic_u32 = AtomicU32::new(0);
                let mut spins = 0u32;
                unsafe {
                    event_park_with_pause(
                        worker_thread.at(),
                        &atomic_u32,
                        &record,
                        allowance,
                        || {
                            spins += 1;
                            if spins == wake_at {
                                assert_eq!(record.ticket.load(SeqCst), 0);
                                atomic_u32.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
                                assert!(
                                    !signal(&record, &atomic_u32, |_| panic!(
                                        "SetEvent must be skipped while spinning"
                                    )),
                                    "waker must skip SetEvent when ticket == 0"
                                );
                            }
                        },
                        |_, _| panic!("WaitForSingleObject must not be called on spin hit"),
                    );
                }
                assert_eq!(spins, wake_at);
                assert_eq!(atomic_u32.load(SeqCst), 1);
                assert_eq!(record.ticket.load(SeqCst), 0);
                assert_eq!(record.generation.load(Relaxed), 0);
            }
        }

        #[test]
        fn hybrid_single_waiter_parks_on_event_after_spin_exhausts() {
            let worker_thread = Worker::of(None);
            let record = Record::new();
            let atomic_u32 = AtomicU32::new(0);
            let raw_handle = create_event();
            assert!(!raw_handle.is_null());
            record.handle.store(raw_handle as usize, Relaxed);
            let spins = AtomicU32::new(0);
            unsafe {
                std::thread::scope(|scope| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let (r_ref, a_ref, spins_ref) = (&record, &atomic_u32, &spins);
                    let producer = scope.spawn(move || {
                        rx.recv_timeout(Duration::from_secs(2)).unwrap();
                        assert_ne!(r_ref.ticket.load(SeqCst), 0);
                        assert_eq!(spins_ref.load(Acquire), 32);
                        a_ref.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
                        assert!(signal(r_ref, a_ref, |h| SetEvent(h)));
                    });
                    event_park_with_pause(
                        worker_thread.at(),
                        &atomic_u32,
                        &record,
                        32,
                        || {
                            spins.fetch_add(1, Release);
                            core::hint::spin_loop();
                        },
                        |h, millis| {
                            assert!((1..=50).contains(&millis));
                            tx.send(()).unwrap();
                            let rc = WaitForSingleObject(h, 2_000);
                            assert_eq!(rc, WAIT_OBJECT_0);
                            rc
                        },
                    );
                    producer.join().unwrap();
                });
                assert_eq!(spins.load(Acquire), 32);
                assert_eq!(atomic_u32.load(SeqCst), 1);
                assert_eq!(record.ticket.load(SeqCst), 0);
                assert_eq!(WaitForSingleObject(raw_handle, 0), WAIT_TIMEOUT);
                CloseHandle(raw_handle);
            }
        }

        #[test]
        fn hybrid_timeout_expiry_after_spin_preserves_awake_zero() {
            let worker_thread = Worker::of(None);
            let record = Record::new();
            let atomic_u32 = AtomicU32::new(0);
            let raw_handle = create_event();
            assert!(!raw_handle.is_null());
            record.handle.store(raw_handle as usize, Relaxed);
            let mut spins = 0u32;
            let mut wait_calls = 0u32;
            let begin = Instant::now();
            unsafe {
                event_park_with_pause(
                    worker_thread.at(),
                    &atomic_u32,
                    &record,
                    16,
                    || {
                        spins += 1;
                        core::hint::spin_loop();
                    },
                    |h, millis| {
                        wait_calls += 1;
                        assert!((1..=50).contains(&millis));
                        WaitForSingleObject(h, millis)
                    },
                );
                CloseHandle(raw_handle);
            }
            assert_eq!(spins, 16);
            assert_eq!(wait_calls, 1);
            assert!(begin.elapsed() >= Duration::from_millis(35));
            assert_eq!(atomic_u32.load(SeqCst), 0);
            assert_eq!(record.ticket.load(SeqCst), 0);
        }

        #[test]
        fn hybrid_multi_waiter_wake_one_wake_all_and_mixed_spin_park() {
            use crate::thread_policy::{QueueWake, wake_exact_with_stats};
            use std::sync::atomic::AtomicBool;

            // Part 1: Wake-one vs wake-all across 4 parked workers.
            let workers: Vec<Worker> = (0..4).map(|_| Worker::of(None)).collect();
            let records = [const { Record::new() }; 4];
            let handles: Vec<HANDLE> = (0..4)
                .map(|index| {
                    let event = create_event();
                    assert!(!event.is_null());
                    records[index].handle.store(event as usize, Relaxed);
                    event
                })
                .collect();
            let slots: Vec<usize> = workers.iter().map(Worker::at).collect();
            let woke_count = AtomicU32::new(0);

            std::thread::scope(|scope| {
                for index in 0..4 {
                    let slot = slots[index];
                    let record = &records[index];
                    let woke = &woke_count;
                    scope.spawn(move || {
                        let a = unsafe { &*((slot + 0x10) as *const AtomicU32) };
                        unsafe {
                            event_park(slot, a, record, 16, |h, millis| {
                                assert!((1..=50).contains(&millis));
                                let rc = WaitForSingleObject(h, 5_000);
                                assert_eq!(rc, WAIT_OBJECT_0);
                                rc
                            });
                        }
                        assert_eq!(a.load(SeqCst), 1);
                        woke.fetch_add(1, Release);
                    });
                }

                let finish = Instant::now() + Duration::from_secs(2);
                while records.iter().any(|record| record.ticket.load(SeqCst) == 0) {
                    assert!(Instant::now() < finish, "all 4 workers must park");
                    std::thread::yield_now();
                }

                let data_word =
                    |number: usize| unsafe { &*((slots[number] + 0x10) as *const AtomicU32) };
                let mut set_events = 0u32;
                let stats1 = wake_exact_with_stats(
                    4,
                    1,
                    QueueWake::Off,
                    false,
                    data_word,
                    |i| {
                        if signal(&records[i], data_word(i), |h| unsafe { SetEvent(h) }) {
                            set_events += 1;
                        }
                    },
                    |_| unreachable!(),
                )
                .unwrap();
                assert_eq!(stats1.woken, 1);
                assert_eq!(set_events, 1);

                let finish = Instant::now() + Duration::from_secs(2);
                while woke_count.load(Acquire) < 1 {
                    assert!(Instant::now() < finish, "wake-one worker did not wake");
                    std::thread::yield_now();
                }
                // Give the other 3 threads a brief beat; they must remain parked.
                std::thread::sleep(Duration::from_millis(5));
                assert_eq!(woke_count.load(Acquire), 1);
                assert_eq!(
                    records
                        .iter()
                        .filter(|record| record.ticket.load(SeqCst) != 0)
                        .count(),
                    3
                );

                // Wake-all wakes the remaining 3 parked workers.
                let mut set_events_rest = 0u32;
                let statistics_all = wake_exact_with_stats(
                    4,
                    4,
                    QueueWake::Off,
                    false,
                    data_word,
                    |i| {
                        if signal(&records[i], data_word(i), |h| unsafe { SetEvent(h) }) {
                            set_events_rest += 1;
                        }
                    },
                    |_| unreachable!(),
                )
                .unwrap();
                assert_eq!(statistics_all.woken, 3);
                assert_eq!(set_events_rest, 3);
            });
            assert_eq!(woke_count.load(Acquire), 4);

            // Part 2: Mixed wake-all (2 parked + 2 spinning) must emit exactly 2 SetEvents.
            for this_worker in &workers {
                this_worker.set_awake(0);
            }
            struct ReleaseOnDrop<'a>(&'a AtomicBool);
            impl Drop for ReleaseOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Release);
                }
            }
            let spinning_ready = AtomicU32::new(0);
            let release_spin = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let _release_guard = ReleaseOnDrop(&release_spin);
                for index in 0..4 {
                    let slot = slots[index];
                    let record = &records[index];
                    let spinning_ready = &spinning_ready;
                    let release_spin = &release_spin;
                    scope.spawn(move || {
                        let a = unsafe { &*((slot + 0x10) as *const AtomicU32) };
                        if index < 2 {
                            unsafe {
                                event_park(slot, a, record, 0, |h, millis| {
                                    assert!((1..=50).contains(&millis));
                                    let rc = WaitForSingleObject(h, 5_000);
                                    assert_eq!(rc, WAIT_OBJECT_0);
                                    rc
                                });
                            }
                        } else {
                            let mut announced = false;
                            unsafe {
                                event_park_with_pause(
                                    slot,
                                    a,
                                    record,
                                    16,
                                    || {
                                        if !announced {
                                            announced = true;
                                            spinning_ready.fetch_add(1, Release);
                                            while !release_spin.load(Acquire)
                                                && a.load(Acquire) == 0
                                            {
                                                std::thread::yield_now();
                                            }
                                        }
                                    },
                                    |_, _| panic!("spinning worker {index} must not park"),
                                );
                            }
                        }
                        assert_eq!(a.load(SeqCst), 1);
                    });
                }

                let finish = Instant::now() + Duration::from_secs(2);
                while records[0].ticket.load(SeqCst) == 0
                    || records[1].ticket.load(SeqCst) == 0
                    || spinning_ready.load(Acquire) < 2
                {
                    assert!(
                        Instant::now() < finish,
                        "mixed pool did not reach ready state"
                    );
                    std::thread::yield_now();
                }

                let data_word =
                    |number: usize| unsafe { &*((slots[number] + 0x10) as *const AtomicU32) };
                let mut set_events = 0u32;
                let statistics = wake_exact_with_stats(
                    4,
                    4,
                    QueueWake::Off,
                    false,
                    data_word,
                    |i| {
                        if signal(&records[i], data_word(i), |h| unsafe { SetEvent(h) }) {
                            set_events += 1;
                        }
                    },
                    |_| unreachable!(),
                )
                .unwrap();
                release_spin.store(true, Release);
                assert_eq!(statistics.woken, 4);
                assert_eq!(
                    set_events, 2,
                    "only the 2 parked workers should incur SetEvent; 2 spinning workers skip it"
                );
            });

            for this_handle in handles {
                unsafe { CloseHandle(this_handle) };
            }
        }

        #[test]
        fn hybrid_rapid_ping_pong_stress_zero_lost_wakeups() {
            use crate::thread_policy::{QueueWake, wake_exact_with_stats};
            use std::sync::atomic::AtomicBool;

            struct AbortOnDrop<'a>(&'a AtomicBool);
            impl Drop for AbortOnDrop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, SeqCst);
                }
            }

            // Single-worker ping-pong across 0, 16, 128, and 512 spin budgets.
            let worker_thread = Worker::of(None);
            let slot = worker_thread.at();
            let record = Record::new();
            let raw_handle = create_event();
            assert!(!raw_handle.is_null());
            record.handle.store(raw_handle as usize, Relaxed);

            let budgets = [0u32, 16, 128, 512];
            let rounds_per_budget = 400u32;
            let total_rounds = budgets.len() as u32 * rounds_per_budget;
            let waiter_round = AtomicU32::new(0);
            let prod_round = AtomicU32::new(0);
            let aborted = AtomicBool::new(false);
            let set_events = AtomicU32::new(0);
            let kernel_waits = AtomicU32::new(0);

            std::thread::scope(|scope| {
                let (r_ref, wr_ref, pr_ref, ab_ref, set_ref, waits_ref) = (
                    &record,
                    &waiter_round,
                    &prod_round,
                    &aborted,
                    &set_events,
                    &kernel_waits,
                );
                let producer = scope.spawn(move || {
                    let _guard = AbortOnDrop(ab_ref);
                    let a = unsafe { &*((slot + 0x10) as *const AtomicU32) };
                    for round in 0..total_rounds {
                        let expect = round + 1;
                        while wr_ref.load(Acquire) < expect {
                            if ab_ref.load(Acquire) {
                                return;
                            }
                            core::hint::spin_loop();
                        }
                        match round % 4 {
                            0 => {}
                            1 => {
                                for _ in 0..24 {
                                    core::hint::spin_loop();
                                }
                            }
                            2 => std::thread::yield_now(),
                            _ => {
                                let finish = Instant::now() + Duration::from_secs(2);
                                while r_ref.ticket.load(SeqCst) == 0 {
                                    if ab_ref.load(Acquire) {
                                        return;
                                    }
                                    assert!(
                                        Instant::now() < finish,
                                        "waiter failed to park on round {round}"
                                    );
                                    std::thread::yield_now();
                                }
                            }
                        }
                        a.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
                        if signal(r_ref, a, |h| unsafe { SetEvent(h) }) {
                            set_ref.fetch_add(1, Relaxed);
                        }
                        pr_ref.store(expect, Release);
                    }
                });

                {
                    let _guard = AbortOnDrop(ab_ref);
                    let a = unsafe { &*((slot + 0x10) as *const AtomicU32) };
                    for round in 0..total_rounds {
                        let spin_iters = budgets[(round / rounds_per_budget) as usize];
                        let expect = round + 1;
                        a.store(0, SeqCst);
                        waiter_round.store(expect, Release);
                        unsafe {
                            event_park(slot, a, &record, spin_iters, |h, millis| {
                                assert!((1..=50).contains(&millis));
                                waits_ref.fetch_add(1, Relaxed);
                                let rc = WaitForSingleObject(h, 5_000);
                                assert_eq!(rc, WAIT_OBJECT_0, "lost wakeup on round {round}");
                                rc
                            });
                        }
                        assert_eq!(a.load(SeqCst), 1, "round {round} returned without claim");
                        while prod_round.load(Acquire) < expect {
                            if ab_ref.load(Acquire) {
                                break;
                            }
                            core::hint::spin_loop();
                        }
                    }
                }
                producer.join().unwrap();
            });
            assert!(
                set_events.load(Relaxed) > 0,
                "stress test must exercise kernel SetEvent wakes"
            );
            assert!(
                set_events.load(Relaxed) < total_rounds,
                "stress test must also exercise zero-syscall spin wakes"
            );
            assert!(kernel_waits.load(Relaxed) > 0);
            unsafe { CloseHandle(raw_handle) };

            // 4-worker pool ping-pong exercising alternating wake-one and wake-all.
            const N: usize = 4;
            const POOL_ROUNDS: u32 = 150;
            let workers: Vec<Worker> = (0..N).map(|_| Worker::of(None)).collect();
            let slots: Vec<usize> = workers.iter().map(Worker::at).collect();
            let records = [const { Record::new() }; N];
            let handles: Vec<HANDLE> = (0..N)
                .map(|index| {
                    let event = create_event();
                    assert!(!event.is_null());
                    records[index].handle.store(event as usize, Relaxed);
                    event
                })
                .collect();
            let completed = [const { AtomicU32::new(0) }; N];
            let stop = AtomicBool::new(false);

            std::thread::scope(|scope| {
                for index in 0..N {
                    let slot = slots[index];
                    let record = &records[index];
                    let finished = &completed[index];
                    let stop = &stop;
                    scope.spawn(move || {
                        let a = unsafe { &*((slot + 0x10) as *const AtomicU32) };
                        loop {
                            a.store(0, SeqCst);
                            if stop.load(SeqCst) {
                                break;
                            }
                            unsafe {
                                event_park(slot, a, record, 128, |h, millis| {
                                    assert!((1..=50).contains(&millis));
                                    let rc = WaitForSingleObject(h, 5_000);
                                    assert_eq!(
                                        rc, WAIT_OBJECT_0,
                                        "pool worker {index} lost wakeup"
                                    );
                                    rc
                                });
                            }
                            if stop.load(SeqCst) {
                                break;
                            }
                            assert_eq!(a.load(SeqCst), 1);
                            finished.fetch_add(1, Release);
                        }
                    });
                }

                let data_word =
                    |number: usize| unsafe { &*((slots[number] + 0x10) as *const AtomicU32) };
                let mut step = 0u32;
                let deadline = Instant::now() + Duration::from_secs(10);
                while completed
                    .iter()
                    .any(|this_completed| this_completed.load(Acquire) < POOL_ROUNDS)
                {
                    assert!(Instant::now() < deadline, "pool stress timed out");
                    let ask = if step % 3 == 0 { 4 } else { 1 };
                    step = step.wrapping_add(1);
                    let _ = wake_exact_with_stats(
                        N,
                        ask,
                        QueueWake::Off,
                        false,
                        data_word,
                        |i| {
                            signal(&records[i], data_word(i), |h| unsafe { SetEvent(h) });
                        },
                        |_| unreachable!(),
                    );
                    if step % 8 == 0 {
                        std::thread::yield_now();
                    }
                }
                stop.store(true, SeqCst);
                for index in 0..N {
                    let word_result = data_word(index);
                    if word_result.compare_exchange(0, 1, SeqCst, Relaxed).is_ok() {
                        signal(&records[index], word_result, |h| unsafe { SetEvent(h) });
                    }
                }
            });

            for this_handle in handles {
                unsafe { CloseHandle(this_handle) };
            }
        }

        #[test]
        fn startup_wait_mode_uses_environment_and_real_pair() {
            init(true);
            let expected = requested(
                std::env::var("VELO_SYSDEP_WAIT_MODE").ok().as_deref(),
                true,
                super::super::job_futex_enabled(),
                crate::thread_policy::linked_recheck_enabled(),
            );
            let event = expected != WaitMode::Address;
            assert_eq!(mode(), expected);
            assert_eq!(active(), event);
            if event {
                assert!(RECORDS.iter().all(|record| !record.handle().is_null()));
            }
            let worker_thread = Worker::of(None);
            let slot = worker_thread.at();
            super::super::profiled_sysdep_wait(slot);
            assert_eq!(worker_thread.awake(), 0);
            assert_eq!(lookup(&RECORDS, slot, false).is_some(), event);
            if event {
                let lookup_result = lookup(&RECORDS, slot, false).unwrap();
                let a = unsafe { &*((slot + 0x10) as *const AtomicU32) };
                std::thread::scope(|scope| {
                    let sender = scope.spawn(|| {
                        let finish = Instant::now() + Duration::from_secs(2);
                        while lookup_result.ticket.load(SeqCst) == 0 {
                            assert!(Instant::now() < finish);
                            std::thread::yield_now();
                        }
                        a.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
                        notify_claim(slot, a);
                    });
                    super::super::profiled_sysdep_wait(slot);
                    sender.join().unwrap();
                });
                assert_eq!(worker_thread.awake(), 1);
                assert_eq!(lookup_result.ticket.load(SeqCst), 0);
            }
        }

        #[test]
        fn startup_wait_mode_defaults_to_event_and_honors_opt_out() {
            const CHILD: &str = "VELO_TEST_SYSDEP_WAIT_MODE_CHILD";
            const EXPECT_SPIN: &str = "VELO_TEST_SYSDEP_EXPECT_SPIN";
            if let Ok(expect) = std::env::var(CHILD) {
                init(true);
                let expected_mode = match expect.as_str() {
                    "event" => WaitMode::Event,
                    "hybrid" => WaitMode::Hybrid,
                    _ => WaitMode::Address,
                };
                assert_eq!(
                    mode(),
                    expected_mode,
                    "VELO_SYSDEP_WAIT_MODE={:?}",
                    std::env::var("VELO_SYSDEP_WAIT_MODE").ok()
                );
                assert_eq!(active(), expected_mode != WaitMode::Address);
                if let Ok(spin) = std::env::var(EXPECT_SPIN) {
                    assert_eq!(hybrid_spin_iters(), spin.parse::<u32>().unwrap());
                }
                if expected_mode == WaitMode::Hybrid {
                    let worker_thread = Worker::of(None);
                    let slot = worker_thread.at();
                    let a = unsafe { &*((slot + 0x10) as *const AtomicU32) };
                    // Pre-register slot by waking immediately when awake == 1.
                    worker_thread.set_awake(1);
                    super::super::sysdep_worker_wait(slot);
                    let lookup_result = lookup(&RECORDS, slot, false)
                        .expect("hybrid wait must register slot even on instant wake");
                    assert_eq!(lookup_result.ticket.load(SeqCst), 0);
                    // Now test a real park + wake through sysdep_worker_wait + notify_claim.
                    worker_thread.set_awake(0);
                    std::thread::scope(|scope| {
                        let sender = scope.spawn(|| {
                            let finish = Instant::now() + Duration::from_secs(2);
                            while lookup_result.ticket.load(SeqCst) == 0 {
                                assert!(Instant::now() < finish);
                                std::thread::yield_now();
                            }
                            a.compare_exchange(0, 1, SeqCst, Relaxed).unwrap();
                            notify_claim(slot, a);
                        });
                        super::super::sysdep_worker_wait(slot);
                        sender.join().unwrap();
                    });
                    assert_eq!(worker_thread.awake(), 1);
                    assert_eq!(lookup_result.ticket.load(SeqCst), 0);
                }
                return;
            }
            let cases: &[(Option<&str>, Option<&str>, &str, Option<&str>)] = &[
                (None, None, "event", None),
                (Some("event"), None, "event", None),
                (Some("hybrid"), None, "hybrid", Some("128")),
                (Some("HYBRID"), Some("256"), "hybrid", Some("256")),
                (Some("hybrid"), Some("0"), "hybrid", Some("0")),
                (Some("futex"), None, "address", None),
                (Some("default"), None, "address", None),
                (Some("address"), None, "address", None),
                (Some("0"), None, "address", None),
                (Some("off"), None, "address", None),
            ];
            for &(mode_environment, spin_environment, expect, expect_spin) in cases {
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command
                    .args(["--exact", std::thread::current().name().unwrap()])
                    .env(CHILD, expect)
                    .env_remove(EXPECT_SPIN)
                    .env_remove("VELO_SYSDEP_WAIT_MODE")
                    .env_remove("VELO_SYSDEP_SPIN_ITERS")
                    .env_remove("VELO_JOB_FUTEX")
                    .env_remove("VELO_SYSDEP_LINKED_RECHECK");
                if let Some(this_mode_environment) = mode_environment {
                    command.env("VELO_SYSDEP_WAIT_MODE", this_mode_environment);
                }
                if let Some(this_spin_environment) = spin_environment {
                    command.env("VELO_SYSDEP_SPIN_ITERS", this_spin_environment);
                }
                if let Some(es) = expect_spin {
                    command.env(EXPECT_SPIN, es);
                }
                let out = command.output().unwrap();
                assert!(
                    out.status.success()
                        && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                    "mode={mode_environment:?} spin={spin_environment:?} out={out:?}"
                );
            }
        }

        #[test]
        fn fallback_handles_large_pools_and_minimum_ask() {
            for event in [true, false] {
                let data_words = [const { AtomicU32::new(0) }; 65];
                data_words[0].store(1, SeqCst);
                let mut calls = vec![];
                for ask in [i32::MIN, 3] {
                    super::super::fallback_wake(
                        65,
                        ask,
                        event,
                        |i| &data_words[i],
                        |i| calls.push(i),
                    );
                }
                assert_eq!(calls, [1, 2]);
            }
        }
    }
}

struct WakeCounters {
    published: AtomicU64,
    extras: AtomicU64,
    failed: AtomicU64,
    signals: AtomicU64,
}

fn note_wake_counts(statistics: WakeStats, signals: u64) {
    static COUNTERS: WakeCounters = WakeCounters {
        published: AtomicU64::new(0),
        extras: AtomicU64::new(0),
        failed: AtomicU64::new(0),
        signals: AtomicU64::new(0),
    };
    use Ordering::Relaxed;
    let c = &COUNTERS;
    if statistics.published != 0 {
        c.published.fetch_add(statistics.published as u64, Relaxed);
    }
    if statistics.extra != 0 {
        c.extras.fetch_add(statistics.extra.into(), Relaxed);
    }
    if statistics.failed != 0 {
        c.failed.fetch_add(statistics.failed.into(), Relaxed);
    }
    if signals != 0 {
        let total = c.signals.fetch_add(signals, Relaxed) + signals;
        if (total - signals) / 4096 != total / 4096 {
            tracing::info!(
                signals = total,
                published = c.published.load(Relaxed),
                extras = c.extras.load(Relaxed),
                failed_cas = c.failed.load(Relaxed),
                "SysDependency exact wakes on pool 0"
            );
        }
    }
}

/// Wake only slots successfully claimed with the remaining wake budget.
extern "system" fn sysdep_wake_workers(pool: usize, total: i32) {
    if !job_futex_enabled() || !SYSDEP_FUTEX_READY.load(Ordering::Acquire) || pool == 0 {
        let initial: extern "system" fn(usize, i32) =
            unsafe { mem::transmute(ORIG_SYSDEP_WAKE.load(Ordering::Acquire)) };
        initial(pool, total);
        return;
    }
    // SAFETY: `pool` is the engine's `SysDependency` worker pool struct.
    unsafe {
        let n = ((pool + 0x14) as *const u32).read() as usize;
        if n == 0 {
            return;
        }
        let slots = (pool as *const usize).read();
        if slots == 0 {
            return;
        }
        let slot = |number: usize| slots + number * 0x40;
        let data_word = |i| &*((slot(i) + 0x10) as *const AtomicU32);
        if crate::thread_policy::exact_wake_enabled() && n <= 64 {
            use crate::thread_policy::{self, QueueWake};
            let policy = thread_policy::queue_wake();
            let traced = tupdate_trace::active();
            let main = (traced || policy != QueueWake::Off)
                && ((pool + 0x10) as *const u32).read_unaligned() == 0;
            let mut signals = 0;
            if let Some(statistics) = thread_policy::wake_exact_with_stats(
                n,
                total,
                if main { policy } else { QueueWake::Off },
                traced && main,
                data_word,
                |i| signals += u64::from(worker_events::notify_claim(slot(i), data_word(i))),
                |limit| thread_policy::published_prefix(pool, limit),
            ) {
                if main && statistics.sleepers > 0 {
                    note_wake_counts(statistics, signals);
                    if traced {
                        let weight =
                            (&*((pool + 0x1c) as *const AtomicU32)).load(Ordering::Relaxed);
                        tupdate_trace::note_wake(
                            0,
                            total,
                            statistics.awake,
                            statistics.sleepers,
                            weight,
                            statistics.published != 0,
                            statistics.woken,
                        );
                    }
                }
                return;
            }
        }
        fallback_wake(n, total, worker_events::active(), data_word, |i| {
            worker_events::notify_claim(slot(i), data_word(i));
        });
    }
}

fn fallback_wake<'a>(
    number: usize,
    ask: i32,
    event: bool,
    data_word: impl Fn(usize) -> &'a AtomicU32,
    mut notify: impl FnMut(usize),
) {
    let mut need = i64::from(ask).min(number as i64);
    atomic::fence(Ordering::SeqCst);
    for index in 0..number {
        need -= i64::from(data_word(index).load(if event {
            Ordering::SeqCst
        } else {
            Ordering::Acquire
        }));
    }
    for index in 0..number {
        if need <= 0 {
            break;
        }
        let word_result = data_word(index);
        if word_result.load(if event {
            Ordering::SeqCst
        } else {
            Ordering::Relaxed
        }) == 0
            && word_result
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
        {
            notify(index);
            need -= 1;
        }
    }
}

/// Replaces `0x221c3b9: mov rcx, [rsi+0x18]; call 0x1784d0` (`WaitForSingleObject`)
/// in `SysDependency` worker sleep with a phase-aware spin followed by a bounded park.
extern "system" fn sysdep_worker_wait(slot: usize) {
    if !job_futex_enabled() {
        let base = SYSDEP_BASE.load(Ordering::Relaxed);
        unsafe {
            let ev = ((slot + 0x18) as *const usize).read();
            let wait_fn: extern "system" fn(usize) = mem::transmute(base + 0x17_84D0);
            wait_fn(ev);
        }
        return;
    }
    unsafe {
        let awake = &*((slot + 0x10) as *const AtomicU32);
        if worker_events::mode() == worker_events::WaitMode::Hybrid {
            if worker_events::park_if_registered(slot, awake) {
                return;
            }
        } else {
            for _ in 0..crate::thread_policy::sysdep_spin_iters() {
                if awake.load(Ordering::Acquire) != 0 {
                    return;
                }
                hint::spin_loop();
            }
            if worker_events::park_if_registered(slot, awake) {
                return;
            }
        }
        if crate::thread_policy::linked_recheck_enabled()
            && crate::thread_policy::linked_job_waiting(slot)
        {
            awake.store(1, Ordering::SeqCst);
            crate::thread_policy::note_linked_recheck_hit();
            return;
        }
        let zero: u32 = 0;
        let _ = WaitOnAddress(
            (awake as *const AtomicU32).cast(),
            (&zero as *const u32).cast(),
            4,
            SYSDEP_WAIT_TIMEOUT_MS,
        );
    }
}

extern "system" fn profiled_sysdep_wait(slot: usize) {
    tupdate_trace::park(slot, || sysdep_worker_wait(slot));
}

fn install_sysdep_futex(base: usize, trace_jobs: bool) {
    SYSDEP_BASE.store(base, Ordering::Release);
    const WAKE_ENTRY: &[u8] = &[
        0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x8B, 0x71, 0x14, 0x48, 0x85,
        0xF6,
    ];
    const WAIT_OLD: &[u8] = &[0x48, 0x8B, 0x4E, 0x18, 0xE8, 0x0E, 0xC1, 0xF5, 0xFD];
    let mut stub = vec![0x48, 0x89, 0xF1, 0xFF, 0x25, 0, 0, 0, 0];
    let wait = if trace_jobs {
        profiled_sysdep_wait
    } else {
        sysdep_worker_wait
    };
    stub.extend((wait as *const () as usize as u64).to_le_bytes());
    unsafe {
        if let Err(e) = velo_loader::detour(
            base + 0x4DA_4240,
            WAKE_ENTRY,
            &[],
            sysdep_wake_workers as *const () as usize,
            &ORIG_SYSDEP_WAKE,
        ) {
            tracing::warn!("SysDependency futex: wake detour not placed: {e}");
            return;
        }
        if let Err(e) = velo_loader::call_stub(base + 0x221_C3B9, WAIT_OLD, &stub) {
            tracing::warn!("SysDependency futex: wait stub not placed: {e}");
            return;
        }
    }
    SYSDEP_FUTEX_READY.store(true, Ordering::Release);
    tracing::info!(
        "SysDependency futex: installed (enabled={})",
        job_futex_enabled()
    );
}

fn install_phase_probe(base: usize) {
    PHASE_BASE.store(base, Ordering::Relaxed);
    const ST_ENTRY: &[u8] = &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC,
        0x28,
    ];
    let _ = unsafe {
        velo_loader::detour(
            base + 0x43C_4370,
            ST_ENTRY,
            &[],
            phase_subrender_task as *const () as usize,
            &ORIG_SUBRENDER_TASK,
        )
    };
    tracing::info!("phase probe: hooked subrender_exec_task (0x43c4370)");
}

/// `frame_game_state_ingame_tick_q` as it was.
static INGAME_TICK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_game_state_ingame_tick_q(state)`: runs between Reflex's
/// pre-tick sleep + `SimulationStart` and `tick_end` (`SimulationEnd` closes
/// early at `frameheap_flip` before RAGE's `T_render` wait; `tick_end` only
/// emits `SimulationEnd` on non-flip ticks via `SIM_OPEN`).
extern "system" fn ingame_ticking(current_state: usize) -> usize {
    // SAFETY: the function as it was; its caller passes the state alone.
    let initial: extern "system" fn(usize) -> usize =
        unsafe { mem::transmute(INGAME_TICK.load(Ordering::Acquire)) };
    reflex::tick_begin();
    let result = initial(current_state);
    reflex::tick_end();
    result
}

/// `frame_post_frame_token` as it was.
static POST_FRAME_TOKEN: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_post_frame_token(token)`, which the render thread
/// calls as it begins a frame: the frame takes its number
/// (`velo_gpu::reflex`), a change of upscaler not yet taken asks for the
/// title's frame reset (`velo_gpu::dlss` `render_frame_begins`), then
/// the function, which posts the item the submit thread runs.
extern "system" fn frame_token_posting(token: u64) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(u64) -> u64 =
        unsafe { mem::transmute(POST_FRAME_TOKEN.load(Ordering::Acquire)) };
    reflex::frame_posted(token);
    dlss::render_frame_begins(token);
    hud_virtual::frame_begins();
    initial(token)
}

/// Detours the title's in-game tick and its render thread's posting of a
/// frame's token item in the image at `base`, if it is a build we have them
/// for: the driver's low latency mode then decides when a frame's
/// simulation starts, the frame's number goes with it to its present, and
/// the render thread's frame begin is where the upscaler asks for a frame reset
/// (the third place, the frame heaps' flip, is a heap event's hook). Call
/// before the title runs.
extern "system" fn profiled_ingame_tick(current_state: usize) -> usize {
    tupdate_trace::tick(|| ingame_ticking(current_state))
}

pub fn reflex(blake3_hex: &str, base: usize, trace_jobs: bool, known: bool) {
    let hooks = hooks::hooks(blake3_hex);
    const NO_TICK: &str = "Reflex's markers have no simulation and its sleep is not called";
    const NO_POST: &str = "no present carries its tick's frame number, and a change of upscaler waits for the next start";
    if phase::enabled() || flight::enabled() {
        install_phase_probe(base);
    }
    worker_events::init(known && blake3_hex == RETAIL_BUILD);
    install_sysdep_futex(base, trace_jobs);
    // SAFETY: the verified title image is mapped and its threads have not started.
    unsafe { tupdate_hle::install(blake3_hex, base) };
    let tick = if trace_jobs {
        profiled_ingame_tick
    } else {
        ingame_ticking
    };
    let places = [
        (
            "frame_game_state_ingame_tick_q",
            hooks.and_then(|this_hooks| this_hooks.ingame_tick),
            tick as *const () as usize,
            &INGAME_TICK,
            NO_TICK,
        ),
        (
            "frame_post_frame_token",
            hooks.and_then(|this_hooks| this_hooks.post_frame_token),
            frame_token_posting as *const () as usize,
            &POST_FRAME_TOKEN,
            NO_POST,
        ),
    ];
    for (name, function, replacement, initial, without) in places {
        let Some(f) = function else {
            tracing::warn!("hook: none for this build ({name}): {without}");
            continue;
        };
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe {
            velo_loader::detour(base + f.rva, f.entry, f.rip_relative, replacement, initial)
        } {
            Ok(()) => {
                tracing::debug!("hook: {name} at title+{:#x} (Reflex)", f.rva);
                if ptr::eq(initial, &POST_FRAME_TOKEN) {
                    dlss::render_thread_hooked();
                }
            }
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; {without}",
                f.rva
            ),
        }
    }
}

/// The two functions that bind a global block's shared table, as they
/// were; where the title's byte per block is and how many blocks there are;
/// the lock one thread holds while a block's table is rewritten; first
/// binds that took the lock, and those of them that found another thread
/// holding it.
static GLOBAL_TABLE_BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[repr(align(64))]
struct AlignedMutex(std::sync::Mutex<()>);
static GLOBAL_TABLE_SHARDS: [AlignedMutex; 64] =
    [const { AlignedMutex(std::sync::Mutex::new(())) }; 64];
static GLOBAL_TABLE_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
thread_local! {
    /// This thread is inside a bind that holds the lock (a block's setter
    /// may bind another block).
    static GLOBAL_TABLE_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Bitmask of `GLOBAL_TABLE_SHARDS` currently held by this thread (prevents reentrant deadlock).
    static HELD_GLOBAL_SHARDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn lock_shard_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let parse_opt = |name: &str| -> Option<bool> {
            let variable_result = env::var(name).ok()?;
            match variable_result.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "off" | "no" => Some(false),
                "1" | "true" | "on" | "yes" => Some(true),
                _ => None,
            }
        };
        let enabled = parse_opt("VELO_LOCK_SHARD")
            .or_else(|| parse_opt("W5-LOCK-SHARD"))
            .unwrap_or(true);
        if enabled {
            tracing::info!("global tables: 64-way sharded bind lock enabled (VELO_LOCK_SHARD=1)");
        }
        enabled
    })
}

struct ShardMaskGuard {
    bit: u64,
}

impl Drop for ShardMaskGuard {
    fn drop(&mut self) {
        let _ = HELD_GLOBAL_SHARDS.try_with(|m| m.set(m.get() & !self.bit));
    }
}

struct InsideGuard {
    entered: bool,
}

impl Drop for InsideGuard {
    fn drop(&mut self) {
        if self.entered {
            GLOBAL_TABLE_INSIDE.set(false);
        }
    }
}

#[inline]
fn global_block_written(index: usize) -> bool {
    let succeeded = index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
        // SAFETY: the title's array of a byte per block, in its image.
        && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
    if succeeded {
        atomic::fence(Ordering::Acquire);
    }
    succeeded
}

fn acquire_global_shard(
    shard: usize,
    index: usize,
    count_contention: bool,
) -> std::sync::MutexGuard<'static, ()> {
    let lock = &GLOBAL_TABLE_SHARDS[shard].0;
    match lock.try_lock() {
        Ok(retained) => retained,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            if count_contention {
                let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
                if waited.is_power_of_two() {
                    tracing::debug!(
                        "global tables: a frame's first bind found another thread in block {index} {waited} times so far, of {} \
                         first binds",
                        GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                    );
                }
            }
            lock.lock().unwrap_or_else(|error| error.into_inner())
        }
    }
}

/// In place of `desc_global_table_bind_gfx_q(context, block)` and
/// `desc_global_table_bind_compute_q(context, block)`: the function, with
/// one thread at a time in it while the block's byte says its table is not
/// written this frame. The first thread rewrites the table and sets the
/// byte; the others wait, find the byte set and bind the address alone, so
/// no thread rewrites a table that another already records draws from
/// (`velo_game::hooks::GlobalTables`). A bind that finds the byte set
/// takes no lock: the byte is set after the last entry is written.
///
/// The title takes no lock here: two threads that find the byte clear both
/// rewrite the table, and a rewrite first writes the entry of the render
/// slot's state as the null view and then puts a view of a fresh copy
/// there. The console's card reads the entries when the lists run, after
/// every rewrite; the layer reads them as each draw is recorded
/// (`velo_gpu` `table_lists`), where a draw on one thread met another
/// thread's rewrite and read that entry as null for one frame.
fn global_table_bound_with_mode(
    sharded: bool,
    index: usize,
    context: u64,
    block: u64,
    initial: extern "system" fn(u64, u64) -> u64,
) -> u64 {
    // Only shard when the build's block table has <= 64 blocks (retail Scarlett has 62)
    // and `index < 64`, guaranteeing a strict 1:1 block-to-shard bijection with zero
    // aliasing and deadlock-free blocking locks across acyclic nested block setters.
    let block_count = GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed);
    if !sharded || block_count > 64 || index >= 64 {
        let stored = index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
            // SAFETY: the title's array of a byte per block, in its image.
            && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0;
        if stored || GLOBAL_TABLE_INSIDE.get() {
            return initial(context, block);
        }
        let retained = match GLOBAL_TABLE_LOCK.try_lock() {
            Ok(retained) => retained,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
                if waited.is_power_of_two() {
                    tracing::debug!(
                        "global tables: a frame's first bind found another thread in one {waited} times so far, of {} \
                         first binds",
                        GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                    );
                }
                GLOBAL_TABLE_LOCK
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
            }
        };
        GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
        // Lists written down (`VELO_DEFER_LISTS`): the tables this rewrite writes
        // are kept from draws being translated until it ends. Under `GLOBAL_TABLE_LOCK`:
        // strictly one rewrite at a time acquires per-table locks (zero AB-BA risk).
        let drained = velo_hle::thin_drain();
        let _inside = InsideGuard { entered: true };
        GLOBAL_TABLE_INSIDE.set(true);
        let result = initial(context, block);
        drop(_inside);
        drop(drained);
        drop(retained);
        return result;
    }

    if global_block_written(index) {
        return initial(context, block);
    }
    let shard = index & 63;
    let bit = 1u64 << shard;
    let held_mask = HELD_GLOBAL_SHARDS.get();
    if held_mask & bit != 0 {
        return initial(context, block);
    }
    let retained = acquire_global_shard(shard, index, true);
    if global_block_written(index) {
        drop(retained);
        return initial(context, block);
    }
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    HELD_GLOBAL_SHARDS.set(held_mask | bit);
    let _mask_guard = ShardMaskGuard { bit };
    let result = initial(context, block);
    drop(_mask_guard);
    drop(retained);
    result
}

fn global_table_bound<const N: usize>(context: u64, block: u64) -> u64 {
    // SAFETY: the function as it was, two integer arguments.
    let initial: extern "system" fn(u64, u64) -> u64 =
        unsafe { mem::transmute(GLOBAL_TABLE_BINDS[N].load(Ordering::Acquire)) };
    let index = block as u32 as usize;
    // Under `VELO_DEFER_LISTS=1`, serialize global-table rewrites via `GLOBAL_TABLE_LOCK`
    // so `thin_drain()` acquires per-table write locks strictly one writer at a time.
    let sharded = lock_shard_enabled() && !velo_hle::thin_on();
    global_table_bound_with_mode(sharded, index, context, block, initial)
}

extern "system" fn global_table_bound_gfx(context: u64, block: u64) -> u64 {
    global_table_bound::<0>(context, block)
}

extern "system" fn global_table_bound_compute(context: u64, block: u64) -> u64 {
    global_table_bound::<1>(context, block)
}

/// Detours the two functions that bind a global block's shared table in
/// the image at `base`, if it is a build we have them for, so that one
/// thread rewrites a block's table in a frame and no other thread records
/// from it meanwhile. Call before the title runs.
pub fn global_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str =
        "threads that record may rewrite a shared table of views while another reads it";
    let Some(tables) = hooks::hooks(blake3_hex).and_then(|value| value.global_tables) else {
        tracing::warn!("hook: none for this build (global tables): {WITHOUT}");
        return;
    };
    GLOBAL_TABLE_WRITTEN[0].store(base + tables.written, Ordering::Relaxed);
    GLOBAL_TABLE_WRITTEN[1].store(tables.blocks, Ordering::Relaxed);
    let binds = [
        (
            "desc_global_table_bind_gfx_q",
            global_table_bound_gfx as *const () as usize,
        ),
        (
            "desc_global_table_bind_compute_q",
            global_table_bound_compute as *const () as usize,
        ),
    ];
    for (((name, hook), f), initial) in binds
        .into_iter()
        .zip(&tables.binds)
        .zip(&GLOBAL_TABLE_BINDS)
    {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (global tables)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; {WITHOUT} (global tables)",
                f.rva
            ),
        }
    }
}

/// The two fill functions as they were (graphics, async compute).
static TABLE_FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// In place of a descriptor table fill `fn(binding block, layout, table)`:
/// the function fills the table, then the layer is told the table and its
/// layout, for the bind that follows on this thread
/// (`velo_gpu::tablefill`).
fn table_filled<const N: usize>(block: u64, layout: u64, table: u64) -> u64 {
    // SAFETY: the function as it was, three integer arguments; it returns
    // nothing, and `rax` is passed back as it comes.
    let initial: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { mem::transmute(TABLE_FILLS[N].load(Ordering::Acquire)) };
    let result = initial(block, layout, table);
    tablefill::filled(table, layout);
    result
}

extern "system" fn table_filled_gfx(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<0>(block, layout, table)
}

extern "system" fn table_filled_compute(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<1>(block, layout, table)
}

/// Detours the two functions that fill a transient descriptor table in the
/// image at `base`, and places the title's array of persistent tables, so
/// that the layer is told what each table a draw binds holds. Without them
/// (another build, or a detour not placed) no transient table is described
/// and every draw or dispatch that reads one is dropped: the layer has no
/// other way to a table's contents. Call before the title runs.
pub fn descriptor_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str =
        "every draw or dispatch that reads a transient descriptor table is dropped";
    let Some(tables) = hooks::hooks(blake3_hex).and_then(|value| value.descriptor_tables) else {
        tracing::error!("hook: none for this build (descriptor table fills): {WITHOUT}");
        return;
    };
    tablefill::persistent_tables(
        base + tables.objects,
        tables.count,
        base + tables.made,
        tables.layout_at,
        tables.table_at,
    );
    let fills = [
        (
            "descriptor_table_fill",
            table_filled_gfx as *const () as usize,
        ),
        (
            "cctx_descriptor_table_fill_impl",
            table_filled_compute as *const () as usize,
        ),
    ];
    for (((name, hook), f), initial) in fills.into_iter().zip(&tables.fills).zip(&TABLE_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        let place =
            || unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) };
        let placed = place().or_else(|e| {
            if unsafe { bridge::yield_to_host(base, f.rva) } {
                place()
            } else {
                Err(e)
            }
        });
        match placed {
            Ok(()) => {
                bridge::host_owns(f.rva, initial);
                tracing::debug!("hook: {name} at title+{:#x} (descriptor tables)", f.rva)
            }
            Err(e) => tracing::error!(
                "hook: {name} at title+{:#x} not placed: {e}; {WITHOUT}",
                f.rva
            ),
        }
    }
}

/// The title's functions as they were, for the write-combined heap's
/// detours below.
#[cfg(feature = "diagnostics")]
static RING_LOCK: AtomicUsize = AtomicUsize::new(0);
static TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RELEASE_PARTS: AtomicUsize = AtomicUsize::new(0);
static RING_FILL: AtomicUsize = AtomicUsize::new(0);
static BUFFER_RELEASE: AtomicUsize = AtomicUsize::new(0);
/// The functions that make rings whose members are taken, as they were.
static TAKEN_RINGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// The functions that make rings whose members are buffer objects, as they
/// were.
static OBJECT_RINGS: [AtomicUsize; 1] = [const { AtomicUsize::new(0) }; 1];
/// The open-lock diagnostic's rings: where their globals are, and their
/// offsets in the image (their names).
#[cfg(feature = "diagnostics")]
static WATCHED_RINGS: [(AtomicUsize, AtomicUsize); 2] =
    [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 2];

/// A title buffer's fields the write-combined heap's events need, as
/// `velo_game::hooks::WcHeapWrites` lays them out, and its bind flags
/// (+0xE, two bytes) for the diagnostics.
///
/// # Safety
/// `resource` is a resource object the title passed to one of its
/// functions, alive for the call.
pub(crate) unsafe fn resource_at(resource: *const u8) -> Resource {
    // SAFETY: by the contract, the object's header.
    unsafe {
        let total = resource.add(8).cast::<u32>().read_unaligned() as usize;
        let stride = (resource.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
        Resource {
            mem_flags: resource.add(0x10).cast::<u16>().read_unaligned(),
            bind: resource.add(0xE).cast::<u16>().read_unaligned(),
            memory: resource.add(0x18).cast::<u64>().read_unaligned() as usize,
            len: total * stride,
        }
    }
}

/// A title lock as it is now (`title_tex_lock`).
///
/// # Safety
/// `lock` is a lock the title passed to one of its functions, alive for
/// the call; its resource, if not null, is alive too.
pub(crate) unsafe fn lock_at(lock: *const u8) -> Lock {
    // SAFETY: by the contract, the lock's 64 bytes and its resource.
    unsafe {
        let resource = lock.add(0x30).cast::<u64>().read_unaligned() as *const u8;
        Lock {
            ptr: lock.cast::<u64>().read_unaligned() as usize,
            size: lock.add(0x18).cast::<u32>().read_unaligned() as usize,
            mode: lock.add(0x3C).read(),
            resource: (!resource.is_null()).then(|| resource_at(resource)),
        }
    }
}

/// In place of `gbuf_ring_lock_write(ring, lock) -> bool` (diagnostics
/// builds): the function (which ends in `tex_lock`, told above), then a
/// lock of a watched ring is told to the open-lock diagnostic.
#[cfg(feature = "diagnostics")]
extern "system" fn ring_locked(ring: usize, lock: *mut u8) -> u64 {
    // SAFETY: as above, two arguments.
    let initial: extern "system" fn(usize, *mut u8) -> u64 =
        unsafe { mem::transmute(RING_LOCK.load(Ordering::Acquire)) };
    let result = initial(ring, lock);
    if result & 0xff != 0 {
        watched_ring_locked(ring, lock);
    }
    result
}

/// A ring lock that succeeded, if the ring is one the open-lock
/// diagnostic watches: its member locked, its members and its counter.
#[cfg(feature = "diagnostics")]
fn watched_ring_locked(ring: usize, lock: *const u8) {
    for (global, name) in &WATCHED_RINGS {
        let global = global.load(Ordering::Relaxed);
        // SAFETY: the title's global, eight bytes in its mapped image.
        if global == 0 || unsafe { (global as *const usize).read_volatile() } != ring {
            continue;
        }
        // SAFETY: the ring the title locked and the lock it passed, alive
        // for this call (`title_gpu_buffer_ring`: members +0, flags +0x18,
        // counter +0x20; the lock's resource +0x30; a member's memory
        // +0x18).
        unsafe {
            let ring_at = ring as *const u8;
            let total: u8 = if ring_at.add(0x18).cast::<u32>().read_unaligned() & 2 != 0 {
                3
            } else {
                2
            };
            let resource = lock.add(0x30).cast::<usize>().read_unaligned();
            let mut members = [0usize; 3];
            let mut member = None;
            for index in 0..total as usize {
                let buffer = ring_at.add(8 * index).cast::<usize>().read_unaligned();
                if buffer != 0 {
                    members[index] = (buffer as *const u8)
                        .add(0x18)
                        .cast::<usize>()
                        .read_unaligned();
                }
                if buffer == resource {
                    member = Some(index as u8);
                }
            }
            let counter = ring_at.add(0x20).cast::<u64>().read_unaligned();
            wcheap::watched_ring_locked(
                name.load(Ordering::Relaxed),
                ring,
                member,
                members,
                total,
                counter,
            );
        }
        return;
    }
}

/// In place of `tex_unlock(lock)`: the end of the write window is told,
/// then the function runs with the lock's mode left for the Unmap it makes
/// (the texture events take it there: `tex_lock` never passes the mode to
/// the API), and the mode is taken back after it.
extern "system" fn tex_unlocking(lock: *mut u8) -> u64 {
    // SAFETY: as above, one argument; `rax` is passed back as it comes.
    let initial: extern "system" fn(*mut u8) -> u64 =
        unsafe { mem::transmute(TEX_UNLOCK.load(Ordering::Acquire)) };
    // SAFETY: the lock the title passed, alive for this call.
    let lock_at_result = unsafe { lock_at(lock) };
    wcheap::unlocking(lock_at_result);
    texevents::unlocking(Some(lock_at_result.mode));
    let result = initial(lock);
    texevents::unlocking(None);
    result
}

/// In place of `gbuf_release(buffer)`: a buffer on borrowed memory is told
/// released (one that owns its memory is told by `gbuf_release_parts`,
/// which this calls) and a buffer over streamed memory ended, its piece
/// with it (`velo_gpu::pieces`: this is where the title ends a buffer
/// object's resource, from every class's destructor and for an object it
/// makes again); then the function runs.
extern "system" fn buffer_released(buffer: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let initial: extern "system" fn(*const u8) -> u64 =
        unsafe { mem::transmute(BUFFER_RELEASE.load(Ordering::Acquire)) };
    // SAFETY: the buffer the title passed, alive for this call.
    let resource = unsafe { resource_at(buffer) };
    pieces::ended(buffer as usize, resource.memory);
    wcheap::buffer_releasing(resource);
    initial(buffer)
}

/// In place of `gbuf_ring_fill(ring, flags, factory) -> bool`: the buffers
/// created while it runs on this thread are ring members.
extern "system" fn ring_filled(ring: *mut u8, flag_bits: u32, factory: *const u8) -> u64 {
    // SAFETY: as above, three arguments; `rax` passed back.
    let initial: extern "system" fn(*mut u8, u32, *const u8) -> u64 =
        unsafe { mem::transmute(RING_FILL.load(Ordering::Acquire)) };
    wcheap::ring_filling(true);
    let result = initial(ring, flag_bits, factory);
    wcheap::ring_filling(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// taken (at most three arguments; the four argument registers are passed
/// as found): the ring members made while it runs on this thread are the
/// GPU's.
extern "system" fn taken_rings_made<const N: usize>(
    number: u64,
    this_number: u64,
    inner_number: u64,
    d: u64,
) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let initial: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { mem::transmute(TAKEN_RINGS[N].load(Ordering::Acquire)) };
    wcheap::taken_rings_making(true);
    let result = initial(number, this_number, inner_number, d);
    wcheap::taken_rings_making(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// buffer objects despite their bind (at most three arguments; the four
/// argument registers are passed as found): the ring members made while it
/// runs on this thread are in the CPU-written class.
extern "system" fn object_rings_made<const N: usize>(
    number: u64,
    this_number: u64,
    inner_number: u64,
    d: u64,
) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let initial: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { mem::transmute(OBJECT_RINGS[N].load(Ordering::Acquire)) };
    wcheap::object_rings_making(true);
    let result = initial(number, this_number, inner_number, d);
    wcheap::object_rings_making(false);
    result
}

/// In place of `gbuf_release_parts(parts)`: the buffer's memory is told
/// released, then the function gives it back.
extern "system" fn buffer_parts_released(pieces: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let initial: extern "system" fn(*const u8) -> u64 =
        unsafe { mem::transmute(RELEASE_PARTS.load(Ordering::Acquire)) };
    // SAFETY: the parts record the title passed, alive for this call.
    let (memory, cpu_kind) = unsafe {
        (
            pieces.add(0x18).cast::<u64>().read_unaligned() as usize,
            pieces.add(0x10).read(),
        )
    };
    wcheap::released(memory, cpu_kind);
    initial(pieces)
}

/// Detours the write-combined heap's write windows (`gbuf_ring_lock_write`,
/// `tex_unlock`) and its buffers' release in the image at `base`, if it is
/// a build we have them for, and has the replacements of `tex_lock` and
/// `gbuf_create_resource` tell their events (`crate::pieces`): what they
/// say makes buffers there final for the host copies
/// (`velo_gpu::wcheap`). Call before the title runs.
pub fn wcheap_final(blake3_hex: &str, base: usize) {
    let Some(writes) = hooks::hooks(blake3_hex).and_then(|value| value.wcheap) else {
        tracing::warn!(
            "hook: none for this build (write-combined heap): nothing in the write-combined heap is final"
        );
        return;
    };
    // The ends first: the release (without it a range would stay final
    // over memory handed to another owner), the unlock, then the lock's
    // event and the ring fill, then the creation's event. A failure leaves
    // the rest unplaced, and what is placed makes nothing final without
    // what follows it. The ring fill goes before the creation's event:
    // without it a ring member could not be told apart from a buffer the GPU
    // is given, and no creation is seen.
    let detours = [
        (
            "gbuf_release_parts",
            &writes.release,
            buffer_parts_released as *const () as usize,
            &RELEASE_PARTS,
        ),
        (
            "tex_unlock",
            &writes.unlock,
            tex_unlocking as *const () as usize,
            &TEX_UNLOCK,
        ),
        (
            "gbuf_ring_fill",
            &writes.ring_fill,
            ring_filled as *const () as usize,
            &RING_FILL,
        ),
    ];
    for (index, (name, f, hook, initial)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed \
                     (write-combined heap)",
                    f.rva
                );
                if index == 2 {
                    crate::pieces::wcheap_hooked(false);
                }
                return;
            }
        }
    }
    crate::pieces::wcheap_hooked(true);
    // The rings whose members are taken: without a hook its rings'
    // members are mirrored ring members, as every other ring's.
    let hooks = [
        taken_rings_made::<0> as *const () as usize,
        taken_rings_made::<1> as *const () as usize,
        taken_rings_made::<2> as *const () as usize,
        taken_rings_made::<3> as *const () as usize,
    ];
    for ((f, hook), initial) in writes.taken_rings.iter().zip(hooks).zip(&TAKEN_RINGS) {
        // SAFETY: as above.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!(
                "hook: a creation of taken rings at title+{:#x} (write-combined heap)",
                f.rva
            ),
            Err(e) => tracing::warn!(
                "hook: a creation of taken rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The rings whose members are buffer objects: without a hook its rings'
    // members are mirrored ring members, as every other ring's with a
    // copy-destination bind.
    let hooks = [object_rings_made::<0> as *const () as usize];
    for ((f, hook), initial) in writes.object_rings.iter().zip(hooks).zip(&OBJECT_RINGS) {
        // SAFETY: as above.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!(
                "hook: a creation of object rings at title+{:#x} (write-combined heap)",
                f.rva
            ),
            Err(e) => tracing::warn!(
                "hook: a creation of object rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The open-lock diagnostic's rings and its detour of the ring lock.
    #[cfg(feature = "diagnostics")]
    {
        let watched = &writes.watched_rings;
        for ((global, name), &image_offset) in WATCHED_RINGS.iter().zip(watched.rings) {
            global.store(base + image_offset, Ordering::Relaxed);
            name.store(image_offset, Ordering::Relaxed);
        }
        wcheap::watch_rings(velo_hle::wcheap::RingWatch {
            tls_index: velo_loader::title_tls_index(),
            flags_at: watched.thread_flags,
            flags_mask: watched.thread_mask,
            live_counter: base + watched.live_counter,
            snapshot_counter: base + watched.snapshot_counter,
        });
        let f = &writes.ring_lock;
        let hook = ring_locked as *const () as usize;
        // SAFETY: as above.
        match unsafe {
            velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &RING_LOCK)
        } {
            Ok(()) => tracing::debug!(
                "hook: gbuf_ring_lock_write at title+{:#x} (write-combined heap, diagnostics)",
                f.rva
            ),
            Err(e) => tracing::debug!(
                "hook: gbuf_ring_lock_write at title+{:#x} not placed: {e}; the watched rings' line is empty \
                 (write-combined heap, diagnostics)",
                f.rva
            ),
        }
    }
    // The release of a buffer on borrowed memory: without it no such
    // buffer is registered (`velo_gpu::wcheap::created_borrowed`), and
    // a piece ends only when its object is made again or the allocator
    // takes its memory back (so too where a failure above left this
    // unplaced).
    let f = &writes.buffer_release;
    let hook = buffer_released as *const () as usize;
    // SAFETY: as above.
    match unsafe {
        velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &BUFFER_RELEASE)
    } {
        Ok(()) => {
            wcheap::borrowed_releases_seen();
            tracing::debug!(
                "hook: gbuf_release at title+{:#x} (write-combined heap; a piece's end)",
                f.rva
            );
        }
        Err(e) => tracing::warn!(
            "hook: gbuf_release at title+{:#x} not placed: {e}; no buffer on borrowed memory is registered \
             (write-combined heap), and no piece ends with its buffer object",
            f.rva
        ),
    }
}

/// The title's upscaler pick as it was, and where its caps are.
static PICK_MODE: AtomicUsize = AtomicUsize::new(0);
static UPSCALER_CAPS: AtomicUsize = AtomicUsize::new(0);

/// Maps the title's native upscaler mode pick using its capability byte and whether
/// a PC upscaler (DLSS/FSR) is answering in this run.
fn map_upscaler_mode(picked: u32, capabilities: u8, pc_upscaler_answers: bool) -> u32 {
    if pc_upscaler_answers {
        if picked == 6 && capabilities & 0x40 != 0 {
            7
        } else {
            picked
        }
    } else if picked == 7 {
        6
    } else {
        picked
    }
}

/// In place of `frame_upscaler_pick_mode() -> u32`: the function itself,
/// then where it picked the title's own upscaler (6) on a device that is
/// not a Series S, FidelityFX (7) under the same condition on the caps as
/// its Series S branch (0x40), read after the call (it fills them on first
/// use), while the settings have DLSS or FSR as the title last took them
/// (`velo_gpu::dlss` `answers`). FidelityFX is then answered by that.
/// When no PC upscaler answers (or the settings chose the title's own),
/// a native Series S FidelityFX pick (7) falls back to the title's own
/// TAA2 (6) so the console's un-translatable FSR4 shaders are not invoked.
extern "system" fn upscaler_mode_picked() -> u32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns the mode in eax.
    let initial: extern "system" fn() -> u32 =
        unsafe { mem::transmute(PICK_MODE.load(Ordering::Acquire)) };
    let picked = initial();
    // SAFETY: the title's global, a byte in its mapped image.
    let capabilities =
        unsafe { (UPSCALER_CAPS.load(Ordering::Relaxed) as *const u8).read_volatile() };
    let answered = map_upscaler_mode(picked, capabilities, dlss::answers());
    dlss::mode_picked(picked, answered);
    if !rrtitle::route_picked(answered) {
        tracing::error!(
            answered,
            "Beer RR raw lost the FidelityFX route and requires a restart"
        );
        process::exit(1);
    }
    answered
}

/// The title's viewport records, as addresses ([`camera_source`]).
static VIEWPORTS: OnceLock<(Viewports, usize, u32)> = OnceLock::new();
static LAST_CAMERA: std::sync::Mutex<Option<Camera>> = std::sync::Mutex::new(None);

/// The calling thread's block of the title's static thread-local data.
/// The title's code reads it as slot 0 of the thread's TLS array (it was
/// built as the process's executable); the loader maps the title as a
/// library with a TLS index of its own and redirects those loads
/// (`velo_loader::title_tls_index`), so code of ours that does what a
/// title function does takes the block from that index. Slot 0 is another
/// module's block: a write at a title offset there lands past its end, in
/// whatever the heap put behind it.
pub(crate) fn title_tls_block() -> Option<usize> {
    let index = velo_loader::title_tls_index()?;
    let array = current_tls_array();
    if array == 0 {
        return None;
    }
    // SAFETY: the loader published a valid title slot in this thread's TLS array.
    let block = unsafe { *((array as *const usize).add(index as usize)) };
    (block != 0).then_some(block)
}

/// The camera of the frame the calling thread draws, from the title's
/// viewport record: the one `pass_postfx_chain_q` takes its upscaler's
/// planes and field of view from, picked as it picks it (by the thread's
/// flags). For frame generation (`velo_gpu::dlssfg`), which checks it
/// against the dispatch.
fn camera() -> Option<Camera> {
    let (v, base, tls_index) = VIEWPORTS.get()?;
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    if array == 0 {
        return None;
    }
    // SAFETY: the thread's TLS array and, if the thread has one, the
    // title's static block in it (the dispatch is recorded by a thread of
    // the title's); the title's globals in its mapped image, the index
    // bounded so that the record read is inside it.
    unsafe {
        let block = ((array + 8 * *tls_index as usize) as *const usize).read();
        if block == 0 {
            return None;
        }
        let flag_bits = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flag_bits & v.thread_mask != 0)]) as *const i32)
            .read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] =
            ((record + v.perspective) as *const [f32; 4]).read_volatile();
        let cam = Camera {
            matrix,
            near,
            far,
            fov_degrees,
            aspect,
        };
        if let Ok(mut lock_guard) = LAST_CAMERA.try_lock() {
            *lock_guard = Some(cam);
        }
        if qa_remote::enabled() {
            qa_remote::publish_camera_pos(
                cam.matrix[3][0],
                cam.matrix[3][1],
                cam.matrix[3][2],
                cam.fov_degrees,
                flight::qpc_now(),
            );
        }
        Some(cam)
    }
}

/// Gives frame generation the title's camera, if this build's viewport
/// records are known; false if not. Call before the title runs.
pub fn camera_source(blake3_hex: &str, base: usize) -> bool {
    let Some(viewports) = hooks::hooks(blake3_hex).and_then(|value| value.viewports) else {
        return false;
    };
    let Some(tls_index) = velo_loader::title_tls_index() else {
        return false;
    };
    let _ = VIEWPORTS.set((viewports, base, tls_index));
    dlssfg::set_camera_source(camera);
    true
}

/// Returns the most recently observed title camera (for `state/spawn_spot.json`), falling back
/// to a volatile read of viewport slot 0 if `camera()` has not run on an upscaler thread yet.
pub fn latest_camera() -> Option<Camera> {
    if let Some(cam) = *LAST_CAMERA
        .lock()
        .unwrap_or_else(|error| error.into_inner())
    {
        return Some(cam);
    }
    let &(get_result, base, _) = VIEWPORTS.get()?;
    if base == 0 {
        return None;
    }
    // SAFETY: mapped title viewport table slot 0 read-only volatile load.
    unsafe {
        let index = ((base + get_result.index[0]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + get_result.table + index as usize * get_result.record;
        let matrix = ((record + get_result.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] =
            ((record + get_result.perspective) as *const [f32; 4]).read_volatile();
        if ![near, far, fov_degrees, aspect]
            .into_iter()
            .all(f32::is_finite)
        {
            return None;
        }
        Some(Camera {
            matrix,
            near,
            far,
            fov_degrees,
            aspect,
        })
    }
}

/// The FidelityFX object's render size as it was.
static FSR_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);

/// The frame reset's callback that sets the sizes, as it was.
static RESET_SIZES: AtomicUsize = AtomicUsize::new(0);

/// The virtual HUD needs the frame boundary even when no external upscaler
/// is available. Reuse an upscaler-installed hook if one already exists.
pub fn frame_reset_for_hud(base: usize, chosen_mode: &UpscalerMode) -> bool {
    if POST_FRAME_TOKEN.load(Ordering::Acquire) == 0 {
        tracing::warn!("HUD frame reset unavailable: render frame hook was not installed");
        return false;
    }
    if RESET_SIZES.load(Ordering::Acquire) != 0 {
        return true;
    }
    let f = &chosen_mode.reset_sizes;
    // SAFETY: this verified build's function is patched before title threads start.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            reset_sizes as *const () as usize,
            &RESET_SIZES,
        )
    } {
        Ok(()) => {
            dlss::reset_hooked(base + chosen_mode.reset_request);
            true
        }
        Err(e) => {
            tracing::warn!("HUD frame reset hook at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

/// In place of `frame_reset_cb_output_render_size()`: what the settings ask
/// of the upscaler is taken (`velo_gpu::dlss` `resetting`), then the function
/// itself, which asks the upscaler's pick and render size, as does every
/// callback of the reset after it.
extern "system" fn reset_sizes() {
    dlss::resetting();
    hud_virtual::resetting();
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns nothing.
    let initial: extern "system" fn() =
        unsafe { mem::transmute(RESET_SIZES.load(Ordering::Acquire)) };
    initial()
}

/// In place of `frame_upscaler_fsr_render_size`: the function itself, then
/// a render size of ours over its results. On a device that is not a
/// Series S the function gives the output size, which no state of the
/// title renders at (its own upscaler renders at 0.6667 of the output on
/// both consoles, its Series S branch here too) and whose render targets
/// the title's write-combined heap has no room for.
/// The render size on the path DLSS or FSR answers is the part of the output size
/// the settings ask for, on the title's grid (`velo_gpu::dlss`
/// `render_size`); the title's own on its consoles is 0.6667, DLSS Quality.
extern "system" fn fsr_render_size(
    fsr: usize,
    width: *mut i32,
    height: *mut i32,
    out_width: i32,
    out_height: i32,
) -> i32 {
    type Original = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let initial: Original = unsafe { mem::transmute(FSR_RENDER_SIZE.load(Ordering::Acquire)) };
    initial(fsr, width, height, out_width, out_height);
    let (w, h) = dlss::render_size(out_width, out_height);
    // SAFETY: the two results the title's function has just written.
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

/// Detours only `frame_upscaler_pick_mode` in the image at `base` so that
/// Series S falls back from FidelityFX (7) to the title's own TAA2 (6)
/// when no PC upscaler is active (`VELO_UPSCALER=off` or none ready).
pub fn upscaler_mode_pick_only(base: usize, chosen_mode: &UpscalerMode) -> bool {
    if PICK_MODE.load(Ordering::Acquire) != 0 {
        return true;
    }
    UPSCALER_CAPS.store(base + chosen_mode.caps, Ordering::Relaxed);
    let f = &chosen_mode.pick;
    let record = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, record, &PICK_MODE) }
    {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x}: fallback to the title's own upscaler when PC upscalers are off",
                f.rva
            );
            true
        }
        Err(e) => {
            tracing::warn!(
                "upscaler: frame_upscaler_pick_mode at title+{:#x} not placed: {e}",
                f.rva
            );
            false
        }
    }
}

/// Detours the title's upscaler pick in the image at `base` so that the
/// FidelityFX path is taken (`VELO_UPSCALER`), and that path's render size;
/// false if not placed, which leaves the pick as it was. Call before the
/// title runs.
pub fn upscaler_mode(base: usize, chosen_mode: &UpscalerMode) -> bool {
    UPSCALER_CAPS.store(base + chosen_mode.caps, Ordering::Relaxed);
    // The render size first: the path is not taken without it.
    let f = &chosen_mode.render_size;
    let record = fsr_render_size as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            record,
            &FSR_RENDER_SIZE,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: frame_upscaler_fsr_render_size at title+{:#x} (VELO_UPSCALER): the settings' part of the output size",
            f.rva
        ),
        Err(error) => {
            println!(
                "dlss           not used: frame_upscaler_fsr_render_size at title+{:#x} not placed: {error}",
                f.rva
            );
            dlss::not_used("a hook of the title's upscaler was not placed");
            return false;
        }
    }
    let f = &chosen_mode.pick;
    let record = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, record, &PICK_MODE) }
    {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x} (VELO_UPSCALER): the FidelityFX path, answered by DLSS or FSR",
                f.rva
            );
            // The frame reset last: a change of the settings while the
            // title runs needs it, the start does not.
            let f = &chosen_mode.reset_sizes;
            let record = reset_sizes as *const () as usize;
            // SAFETY: as above.
            match unsafe {
                velo_loader::detour(base + f.rva, f.entry, f.rip_relative, record, &RESET_SIZES)
            } {
                Ok(()) => {
                    dlss::reset_hooked(base + chosen_mode.reset_request);
                    tracing::debug!(
                        "hook: frame_reset_cb_output_render_size at title+{:#x} (VELO_UPSCALER): the settings' \
                         upscaler and render size taken at the title's frame reset",
                        f.rva
                    );
                }
                Err(e) => tracing::warn!(
                    "upscaler: frame_reset_cb_output_render_size at title+{:#x} not placed: {e}; a change of upscaler \
                     or its render size waits for the next start",
                    f.rva
                ),
            }
            true
        }
        Err(error) => {
            println!(
                "dlss           not used: frame_upscaler_pick_mode at title+{:#x} not placed: {error}",
                f.rva
            );
            dlss::not_used("a hook of the title's upscaler was not placed");
            false
        }
    }
}

/// `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` as they were.
static BVH_ALLOC: AtomicUsize = AtomicUsize::new(0);
static BVH_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer's card address
/// (`velo_gpu::bvh::structure_block`), or what the function as it was makes, a block of the
/// write-combined heap.
extern "system" fn bvh_alloc(size: u64) -> u64 {
    bvh::structure_block(size, |size| {
        // SAFETY: the function as it was, which takes the size and returns the address.
        let initial: extern "system" fn(u64) -> u64 =
            unsafe { mem::transmute(BVH_ALLOC.load(Ordering::Acquire)) };
        initial(size)
    })
}

/// In place of `xmem_free_bvh(memory)`: the layer ends what it holds at the address
/// (`velo_gpu::bvh::structure_freed`), then the function as it was gives the memory back
/// unless it was a buffer of the layer's. The function returns nothing (it ends in jumps to
/// the two frees, or returns what a test left in `rax`; the callers read in the database call
/// it for nothing back), so 0 stands for it when it does not run.
extern "system" fn bvh_freed(memory: u64) -> u64 {
    if !bvh::structure_freed(memory) {
        return 0;
    }
    // SAFETY: the function as it was, which takes the address; its `rax` is passed back.
    let initial: extern "system" fn(u64) -> u64 =
        unsafe { mem::transmute(BVH_FREE.load(Ordering::Acquire)) };
    initial(memory)
}

/// Detours `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` in the image at `base`, both or
/// neither (both entries compared first), and gives `velo_gpu::bvh` the structure arena's
/// global and the allocation-failure counts. True when both are in place: only then may the
/// builder's imports be hooked (`run.rs` `bvh_builder`), so that the title's structure memory
/// is the layer's buffers exactly when the layer builds the title's structures. Until the
/// imports are hooked the detours run the functions as they were. Call before the title runs.
pub fn bvh_memory(blake3_hex: &str, base: usize) -> bool {
    let hooks = hooks::hooks(blake3_hex);
    let (Some(allocation), Some(free), Some(arena)) = (
        hooks.and_then(|this_hooks| this_hooks.bvh_alloc),
        hooks.and_then(|this_hooks| this_hooks.bvh_free),
        hooks.and_then(|this_hooks| this_hooks.bvh_arena),
    ) else {
        tracing::warn!(
            "hook: none for this build (xmem_alloc_wc_256_or_break, xmem_free_bvh, g_mem_bvh_arena_q)"
        );
        return false;
    };
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = [("xmem_alloc_wc_256_or_break", allocation), ("xmem_free_bvh", free)]
        .into_iter()
        .find(|(_, f)| unsafe { slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f)) = differs {
        tracing::warn!(
            "hook: {name} at title+{:#x} is not the code the table names",
            f.rva
        );
        return false;
    }
    bvh::arena_at(
        base + arena,
        hooks
            .and_then(|this_hooks| this_hooks.bvh_alloc_fail)
            .map(|image_offset| base + image_offset),
    );
    let placed = [
        (
            "xmem_alloc_wc_256_or_break",
            allocation,
            bvh_alloc as *const () as usize,
            &BVH_ALLOC,
        ),
        (
            "xmem_free_bvh",
            free,
            bvh_freed as *const () as usize,
            &BVH_FREE,
        ),
    ];
    for (name, f, hook, initial) in placed {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry
        // compared above, and no title code runs yet. A detour placed before the other fails
        // runs the function as it was until the imports are hooked, which they then are not.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (host ray tracing)", f.rva),
            Err(e) => {
                tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                return false;
            }
        }
    }
    true
}

/// `desc_view_pool_free` as it was.
static VIEW_POOL_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `desc_view_pool_free(slot)`: the layer is told that the
/// slot is no texture's any more; the slot's record is made to read as no
/// view and the slot is held back from the title's pool until no list in
/// flight can name it, when the function as it was pushes it
/// (`velo_gpu::slotfree`); then the layer is told that the slot holds no
/// view (`velo_gpu::descriptor`). The function's `rax` was its
/// compare-and-exchange's leftover, which no caller reads:
/// `desc_view_free_slot` and `gbuf_release_parts` return nothing, and
/// `desc_view_free_slot_nocheck` leaves `rax` as it came when the view has
/// no slot.
extern "system" fn view_pool_freed(slot: u64) -> u64 {
    velo_hle::view_slot_freeing(slot);
    slotfree::defer(slot);
    velo_hle::view_slot_freed(slot);
    0
}

/// Detours `desc_view_pool_free` in the image at `base`, if it is a build
/// we have it for: a view slot the title frees is told to the layer, which
/// no device call does. Call before the title runs.
pub fn view_pool_free(blake3_hex: &str, base: usize) {
    const WITHOUT: &str =
        "a freed view slot is found by the sweep of the buffer views picked by index";
    let Some(f) = hooks::hooks(blake3_hex).and_then(|value| value.view_pool_free) else {
        tracing::warn!("hook: none for this build (desc_view_pool_free): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            view_pool_freed as *const () as usize,
            &VIEW_POOL_FREE,
        )
    } {
        Ok(()) => {
            slotfree::placed(VIEW_POOL_FREE.load(Ordering::Acquire));
            tracing::debug!(
                "hook: desc_view_pool_free at title+{:#x} (freed view slots, held back from the pool)",
                f.rva
            );
        }
        Err(e) => tracing::warn!(
            "hook: desc_view_pool_free at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
}

/// In place of `tex_stream_band_from_thresholds(d2, thresholds, n, scale)`:
/// the title's band (`velo_game::hooks` `Hooks::stream_band` has its
/// rule), less the levels the texture detail or the streaming pressure
/// asks for at that band (`velo_hle::cardmem::band_drop`), at least 0.
///
/// The title asks for a texture's levels by band, one mip level a band, 3
/// the finest, from its distance against thresholds four times apart (two
/// times in distance). So every band less k is every streamed texture asked
/// for k levels coarser at every distance: the finest k levels of those
/// near the camera, and as far out as their bands reach. Scaling the
/// thresholds instead (the title's free-memory scale, the view's scale
/// terms) moves the bands outward but leaves the nearest textures whole, and
/// misses paths that build thresholds without that term or shrinks the
/// range of entities streamed at all. The title drops the
/// levels through its own jobs and sets its own views; a texture whose
/// class has fewer levels is capped by the title after this, as before.
extern "system" fn stream_band(d2: f32, thresholds: *const f32, number: u32, factor: f32) -> u32 {
    let x = d2 * factor;
    // With none the title reads nothing (the pointer need not be one).
    let i = if number == 0 {
        0
    } else {
        // SAFETY: the title's `n` thresholds, as the function it replaces
        // reads them.
        let thresholds = unsafe { slice::from_raw_parts(thresholds, number as usize) };
        thresholds
            .iter()
            .position(|&threshold| threshold > x)
            .unwrap_or(number as usize)
    };
    let band = 3u32.saturating_sub(i as u32);
    band.saturating_sub(cardmem::band_drop(band))
}

/// Replaces the title's band choice of streamed textures in the image at
/// `base` ([`stream_band`]), if it is a build we have it for: the texture
/// detail of the menu then takes effect. Call before the title runs.
pub fn stream_band_choice(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the texture detail option does nothing";
    let Some(f) = hooks::hooks(blake3_hex).and_then(|value| value.stream_band) else {
        tracing::warn!("hook: none for this build (tex_stream_band_from_thresholds): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry compared by
    // the call; the replacement has the function's signature and no title code runs yet.
    match unsafe { velo_loader::replace(base + f.rva, f.entry, stream_band as *const () as usize) }
    {
        Ok(()) => {
            cardmem::texture_drop_placed();
            tracing::debug!(
                "hook: tex_stream_band_from_thresholds at title+{:#x} replaced (texture detail)",
                f.rva
            );
        }
        Err(e) => tracing::warn!(
            "hook: tex_stream_band_from_thresholds at title+{:#x} not replaced: {e}; {WITHOUT}",
            f.rva
        ),
    }
}

/// `frame_settings_mgr_apply` and `frame_settings_mgr_update` as they were.
static SETTINGS_APPLY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SETTINGS_UPDATE: AtomicUsize = AtomicUsize::new(0);
/// `frame_settings_mgr_needs_update` as it was.
static SETTINGS_ASK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_settings_mgr_apply(manager, settings, flag)`: the
/// layer's settings go into the block (`velo_hle::settings`), then the
/// function applies it. Every reader of the settings reads them from the
/// block this makes current.
extern "system" fn settings_applied(manager: usize, settings: usize, flag: u32) -> u64 {
    // SAFETY: the title's settings block, 0x6F8 bytes, which it is about to
    // read whole on this thread.
    unsafe { settings::applying(settings as *mut u8) };
    // SAFETY: the function as it was, with its own arguments.
    let initial: extern "system" fn(usize, usize, u32) -> u64 =
        unsafe { mem::transmute(SETTINGS_APPLY.load(Ordering::Acquire)) };
    initial(manager, settings, flag)
}

/// In place of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted (`velo_hle::settings`). The function takes its one
/// argument in rcx and returns in al.
#[cfg(feature = "diagnostics")]
extern "system" fn settings_updated(manager: usize) -> u64 {
    // SAFETY: the title's settings manager.
    unsafe { settings::updating(manager) };
    // SAFETY: the function as it was, with its argument.
    let initial: extern "system" fn(usize) -> u64 =
        unsafe { mem::transmute(SETTINGS_UPDATE.load(Ordering::Acquire)) };
    initial(manager)
}

/// In place of `frame_settings_mgr_needs_update(manager)`, the condition
/// of the update's node: a change of the layer's settings that takes
/// effect in this run goes to the manager's set first
/// (`velo_hle::settings::asking`), then the condition answers with what
/// the set left pending. One argument in rcx; `al` returned.
extern "system" fn settings_asked(manager: usize) -> u64 {
    // SAFETY: the title's settings manager, at the entry of its update's
    // condition.
    unsafe { settings::asking(manager) };
    // SAFETY: the function as it was, with its argument.
    let initial: extern "system" fn(usize) -> u64 =
        unsafe { mem::transmute(SETTINGS_ASK.load(Ordering::Acquire)) };
    initial(manager)
}

/// `pass_rain_collision_render_prepare_q` as it was.
static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);

/// In place of `pass_rain_collision_render_prepare_q(phase)`: the function
/// copies the phase's view for its depth draws, then the layer copies the
/// height range that goes with that view (`velo_hle::rainrange`).
extern "system" fn rain_collision_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, with its own argument.
    let initial: extern "system" fn(usize) -> u64 =
        unsafe { mem::transmute(RAIN_PREPARE.load(Ordering::Acquire)) };
    let result = initial(phase);
    // SAFETY: the rain collision phase object, whose prepare this is.
    unsafe { rainrange::prepared(phase) };
    result
}

/// In place of `pass_rain_collision_phase_get()` at the height map build's
/// two calls: the load after each reads the copy's top or bottom.
extern "system" fn rain_height_range_read() -> usize {
    rainrange::read()
}

/// Detours the rain collision phase's prepare and retargets the height
/// map build's two reads of the phase's height range in the image at
/// `base`, if it is a build we have them for: the build then turns a
/// frame's depth into heights with the range that depth was drawn with,
/// not with what the next tick has made of it (`velo_hle::rainrange`).
/// Call before the title runs.
/// Whether `VELO_AIM_VIGNETTE` (with fallback to `VELO_VIGNETTE`) keeps the aiming/high-speed
/// spotmeter vignette enabled.
///
/// Precedence:
/// 1. Explicit non-empty `VELO_AIM_VIGNETTE` (`0`/`off`/`false`/`no` -> disabled, else enabled).
/// 2. Otherwise, if `VELO_VIGNETTE` is `0`/`off`/`false`/`no`, aim & speed vignette is also disabled
///    so turning "Vignette (Dark Edges)" off removes all three edge-darkening paths unless the
///    user explicitly sets `VELO_AIM_VIGNETTE=1`.
/// 3. Enabled by default.
fn aim_vignette_enabled(aim_value: Option<&str>, vignette_value: Option<&str>) -> bool {
    let is_off = |v: &str| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    };
    if let Some(v) = aim_value.map(str::trim).filter(|item| !item.is_empty()) {
        return !is_off(v);
    }
    if let Some(v) = vignette_value
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        return !is_off(v);
    }
    true
}

/// Validates both spotmeter guards before patching either `jne rel8` -> `jmp rel8`,
/// and rolls back the first patch atomically if the second patch fails.
fn apply_aim_vignette_patches<FRead, FPatch>(
    aim_vignette: &AimVignette,
    base: usize,
    mut read_guard: FRead,
    mut patch_bytes: FPatch,
) -> Result<[usize; 2], String>
where
    FRead: FnMut(usize, usize) -> Vec<u8>,
    FPatch: FnMut(usize, &[u8], &[u8]) -> Result<(), String>,
{
    for (image_offset, raw_bytes) in aim_vignette.guards {
        let located = read_guard(base + image_offset, raw_bytes.len());
        if located.as_slice() != raw_bytes {
            return Err(format!(
                "title+{image_offset:#x} is {located:02x?}, expected {raw_bytes:02x?}"
            ));
        }
    }
    let [aim, fast] = aim_vignette.jumps();
    let [(_, a), (_, f)] = aim_vignette.guards;
    let jne = |bytes: &[u8]| [bytes[bytes.len() - 2], bytes[bytes.len() - 1]];
    let jmp = |bytes: &[u8]| [0xEB, bytes[bytes.len() - 1]];
    patch_bytes(base + aim, &jne(a), &jmp(a))?;
    if let Err(error) = patch_bytes(base + fast, &jne(f), &jmp(f)) {
        let _ = patch_bytes(base + aim, &jmp(a), &jne(a));
        return Err(error);
    }
    Ok([aim, fast])
}

/// Leaves out the darker edge vignette when aiming or moving fast in the image at `base`
/// when `VELO_AIM_VIGNETTE=0` (or `VELO_VIGNETTE=0` unless `VELO_AIM_VIGNETTE=1`), if this build
/// has an `AimVignette` entry: both `jne rel8` guards are checked before either is rewritten to
/// `jmp rel8`, with atomic rollback on second-patch failure. Startup-only; call before the title runs.
///
/// Community spotmeter vignette patch (GPL-3.0-or-later).
pub fn aim_vignette(blake3_hex: &str, base: usize) {
    let aim_environment = env::var("VELO_AIM_VIGNETTE").ok();
    let vig_environment = env::var("VELO_VIGNETTE").ok();
    if aim_vignette_enabled(aim_environment.as_deref(), vig_environment.as_deref()) {
        return;
    }
    let Some(p) = hooks::hooks(blake3_hex).and_then(|value| value.aim_vignette.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (aim and speed vignette): disabled setting does nothing"
        );
        return;
    };
    let finished = apply_aim_vignette_patches(
        p,
        base,
        |address, length| {
            // SAFETY: verified exact build image mapped at `base`; reading code bytes before title runs.
            unsafe { slice::from_raw_parts(address as *const u8, length) }.to_vec()
        },
        |address, previous, updated| {
            // SAFETY: verified exact build image mapped at `base`, guards matched, no title threads running yet.
            unsafe { velo_loader::patch(address, previous, updated) }
                .map_err(|error| error.to_string())
        },
    );
    match finished {
        Ok([aim, fast]) => tracing::info!(
            "hook: aim and speed vignette left out: jne -> jmp at title+{aim:#x} and title+{fast:#x}"
        ),
        Err(e) => tracing::warn!("hook: aim and speed vignette not left out: {e}"),
    }
}

pub fn rain_height_range(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the height map's build reads the range as the tick leaves it (heights off for a frame when it changes)";
    let Some(r) = hooks::hooks(blake3_hex).and_then(|value| value.rain_height_range.as_ref())
    else {
        tracing::warn!("hook: none for this build (rain height range): {WITHOUT}");
        return;
    };
    for site in &r.reads {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`.
        if unsafe { slice::from_raw_parts((base + site.rva) as *const u8, 5) } != site.bytes {
            tracing::warn!(
                "hook: the height map build's call at title+{:#x} is not the code the table names: {WITHOUT}",
                site.rva
            );
            return;
        }
    }
    rainrange::hooked(r);
    let f = &r.prepare;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            rain_collision_prepared as *const () as usize,
            &RAIN_PREPARE,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: pass_rain_collision_render_prepare_q at title+{:#x} (the height range copied with the view)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "hook: pass_rain_collision_render_prepare_q at title+{:#x} not placed: {e}; {WITHOUT}",
                f.rva
            );
            return;
        }
    }
    for site in &r.reads {
        // SAFETY: a direct call of this exact image, compared above; the hook has the called
        // function's signature; no title code runs yet.
        match unsafe {
            velo_loader::call_site(
                base + site.rva,
                &site.bytes,
                rain_height_range_read as *const () as usize,
            )
        } {
            Ok(()) => tracing::debug!(
                "hook: the height map build's call at title+{:#x} reads the copied height range",
                site.rva
            ),
            Err(error) => panic!(
                "the height map build's call at title+{:#x} not changed after it was compared: {error}; its two reads would \
                 be of different ranges",
                site.rva
            ),
        }
    }
}

/// Detours the title's settings apply and its settings manager's update
/// in the image at `base`, if it is a build we have them for: the layer's
/// settings (the settings file and the menu, `velo_hle::settings`,
/// among them the frame-rate cap of `VELO_FRAME_RATE`) reach the title
/// at its own points. Call before the title runs, after the settings are
/// loaded.
pub fn settings(blake3_hex: &str, base: usize) {
    let Some(m) = hooks::hooks(blake3_hex).and_then(|value| value.settings.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (frame_settings_mgr_apply): the title's settings are not changed"
        );
        return;
    };
    let f = &m.apply;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            settings_applied as *const () as usize,
            &SETTINGS_APPLY,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: frame_settings_mgr_apply at title+{:#x} (settings)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "settings: frame_settings_mgr_apply at title+{:#x} not placed: {e}; the title's settings are not changed",
                f.rva
            );
            return;
        }
    }
    let f = &m.needs_update;
    // SAFETY: as above.
    let alive = match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            settings_asked as *const () as usize,
            &SETTINGS_ASK,
        )
    } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_settings_mgr_needs_update at title+{:#x} (settings changed while the title runs)",
                f.rva
            );
            true
        }
        Err(e) => {
            tracing::warn!(
                "settings: frame_settings_mgr_needs_update at title+{:#x} not placed: {e}; every change waits for the next start",
                f.rva
            );
            false
        }
    };
    #[cfg(feature = "diagnostics")]
    {
        let f = &m.update;
        // SAFETY: as above.
        match unsafe {
            velo_loader::detour(
                base + f.rva,
                f.entry,
                f.rip_relative,
                settings_updated as *const () as usize,
                &SETTINGS_UPDATE,
            )
        } {
            Ok(()) => tracing::debug!(
                "hook: frame_settings_mgr_update at title+{:#x} (counted)",
                f.rva
            ),
            Err(e) => tracing::debug!(
                "settings: frame_settings_mgr_update at title+{:#x} not placed: {e}; its calls are not counted",
                f.rva
            ),
        }
    }
    settings::hooked(m, alive);
}

/// Installs always-on Q3 RT guards, Experimental RT (Q2+/Q3), and live RT Ultra denoiser preset.
pub fn rt_ultra(blake3_hex: &str, base: usize) -> anyhow::Result<()> {
    if hooks::hooks(blake3_hex)
        .and_then(|value| value.lod_scale.as_ref())
        .is_none()
    {
        tracing::warn!("RT Ultra: skipped (not the retail build)");
        rrtitle::refuse_at_boot("not_retail_build");
        return Ok(());
    }
    let reset_hooked = rtultra::install(base);
    rrtitle::arm_at_boot(base, reset_hooked).map_err(anyhow::Error::msg)?;
    if settings::live() {
        return Ok(());
    }
    rrtitle::probe_unavailable("no_frame_hook");
    let started = Builder::new().name("velo-rt-ultra".to_owned()).spawn(|| {
        loop {
            rtultra::frame();
            thread::sleep(std::time::Duration::from_millis(250));
        }
    });
    if let Err(error) = started {
        tracing::warn!("RT Ultra: fallback thread did not start: {error}");
    }
    Ok(())
}

/// Registers the title's world LOD scale global so `lod_scale` sticks across
/// startup and subsystem overwrites. Runs per-frame via `settings::asking` when live, or
/// on a lightweight background thread if the settings update hook was unavailable.
pub fn lod_scale(blake3_hex: &str, base: usize) {
    let Some(r) = hooks::hooks(blake3_hex).and_then(|value| value.lod_scale.as_ref()) else {
        tracing::warn!("hook: none for this build (lod scale hold)");
        return;
    };
    settings::lod_scale_at(base + r.scale);
    if settings::live() {
        return;
    }
    tracing::info!("settings: settings update not live; world lod_scale held by background thread");
    let started = Builder::new().name("velo-lod".to_owned()).spawn(|| {
        loop {
            settings::lod_scale_once();
            thread::sleep(std::time::Duration::from_millis(500));
        }
    });
    if let Err(error) = started {
        tracing::warn!("settings: lod_scale thread did not start: {error}");
    }
}

/// The title's camera selector as it was, the accessor of the object that
/// holds the view mode, and the mode's offset in it
/// (`velo_game::hooks::FirstPerson`).
static FIRST_PERSON_SELECT: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_STATE: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_MODE_AT: AtomicUsize = AtomicUsize::new(0);

/// At the entry of the title's camera selector, on its camera thread: the
/// view mode is held at first person or given back
/// (`velo_hle::firstperson`).
extern "C" fn first_person_selecting() {
    // SAFETY: the title's own accessor, which takes no arguments, called on the camera thread
    // as the title calls it.
    let current_state = unsafe {
        mem::transmute::<usize, extern "C" fn() -> usize>(
            FIRST_PERSON_STATE.load(Ordering::Acquire),
        )
    }();
    if current_state != 0 {
        // SAFETY: the live object whose view mode the title's own test reads.
        unsafe {
            firstperson::selecting(
                (current_state + FIRST_PERSON_MODE_AT.load(Ordering::Acquire)) as *mut u32,
            )
        };
    }
}

/// In place of the camera selector, whose arguments are not known: the
/// flags and every register a caller may pass something in are kept over
/// [`first_person_selecting`] (called with its shadow space, the stack on
/// 16 bytes), then the selector as it was runs with them.
#[unsafe(naked)]
extern "C" fn first_person_select() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {selecting}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {original}]",
        selecting = sym first_person_selecting,
        original = sym FIRST_PERSON_SELECT,
    )
}

/// Detours the title's camera selector in the image at `base`, if it is a
/// build we have it for: the `first_person` option (the settings file, the
/// menu's row, F7) then switches the title's first-person view. Call
/// before the title runs.
pub fn first_person(blake3_hex: &str, base: usize) {
    let Some(p) = hooks::hooks(blake3_hex).and_then(|value| value.first_person.as_ref()) else {
        tracing::warn!(
            "hook: none for this build (camera selector): the first-person option does nothing"
        );
        return;
    };
    FIRST_PERSON_STATE.store(base + p.view_state, Ordering::Release);
    FIRST_PERSON_MODE_AT.store(p.view_mode_at, Ordering::Release);
    let f = &p.select;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; the hook keeps the selector's registers and stack.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            first_person_select as *const () as usize,
            &FIRST_PERSON_SELECT,
        )
    } {
        Ok(()) => {
            tracing::debug!(
                "hook: the camera selector at title+{:#x} (first-person view, F7 or the menu)",
                f.rva
            );
            unsafe { first_person_fov::install(blake3_hex, base) };
        }
        Err(e) => tracing::warn!(
            "hook: the camera selector at title+{:#x} not placed: {e}; the first-person option does nothing",
            f.rva
        ),
    }
}

/// Upstream community patch (GPL-3.0):
/// removes the title's ~330 deg/s camera turn-rate clamp between two frames,
/// which made the motion vectors of fast mouse flicks far too short and caused
/// DLSS/XeSS/FG ghosting & breakup (`VELO_TURN_LIMIT=1` leaves the clamp in place).
/// Call before the title runs.
pub fn turn_limit(blake3_hex: &str, base: usize) {
    let Some(l) = hooks::hooks(blake3_hex).and_then(|value| value.turn_limit) else {
        tracing::warn!(
            "hook: none for this build (turn limit): the motion vectors of fast turns stay short"
        );
        return;
    };
    if matches!(
        std::env::var("VELO_TURN_LIMIT")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("1" | "on" | "ON" | "true" | "TRUE" | "yes" | "YES")
    ) {
        tracing::info!(
            "hook: the title's limit on the camera's turn between frames is left (VELO_TURN_LIMIT=1)"
        );
        return;
    }
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; the bytes are checked before they are changed.
    match unsafe { velo_loader::patch(base + l.rva, l.old, l.new) } {
        Ok(()) => tracing::info!(
            "hook: motion vectors follow the camera through fast turns (title+{:#x})",
            l.rva
        ),
        Err(e) => tracing::warn!(
            "hook: the turn limit at title+{:#x} not patched: {e}; the motion vectors of fast turns stay short",
            l.rva
        ),
    }
}

/// Whether an opt-in `VELO_*` lever is on (`1`, `true` or `on`); unset or anything else is off.
pub fn parse_opt_in(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|this_value| {
        this_value == "1"
            || this_value.eq_ignore_ascii_case("true")
            || this_value.eq_ignore_ascii_case("on")
    })
}

unsafe fn place_dyn_compaction(load: Load, base: usize) -> Result<(), DetourError> {
    unsafe { velo_loader::patch(base + load.rva, load.old, load.new) }
}

/// `VELO_GUT_DYN_COMPACTION=1`: the title never turns on dynamic BLAS compaction, so its
/// dynamic bottom levels stop asking for compaction the layer rejects. Call before the title runs.
pub fn dyn_compaction(blake3_hex: &str, base: usize) {
    if !parse_opt_in(env::var("VELO_GUT_DYN_COMPACTION").ok().as_deref()) {
        return;
    }
    let Some(l) = hooks::hooks(blake3_hex).and_then(|value| value.dyn_compaction) else {
        tracing::warn!("hook: none for this build (dynamic BLAS compaction gut)");
        return;
    };
    match unsafe { place_dyn_compaction(l, base) } {
        Ok(()) => tracing::info!(
            "hook: dynamic BLAS compaction left off (title+{:#x})",
            l.rva + 13
        ),
        Err(e) => tracing::warn!(
            "hook: dynamic BLAS compaction gut at title+{:#x} not placed: {e}",
            l.rva
        ),
    }
}

/// One title TLAS create seen by `VELO_TLAS_AUDIT=1`: its scene and partition, instance count and top flag bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlasCreate {
    pub scene: Option<u32>,
    pub partition: Option<u32>,
    pub instances: u32,
    pub flags: u32,
}

const TLAS_AUDIT_CALLS: u32 = 128;
const TLAS_AUDIT_MAX_SCENES: u32 = 64;
static TLAS_AUDIT_AT: OnceLock<(usize, TlasAudit)> = OnceLock::new();
static TLAS_AUDIT_SEEN: AtomicU32 = AtomicU32::new(0);

/// Decodes a TLAS create from its description word, its partition bit, and the scene whose partition lists are `lists`.
pub fn tlas_create(
    data_word: u32,
    partition_bit: u64,
    lists: u64,
    scenes: u32,
    scene_lists: impl Fn(u32) -> u64,
) -> TlasCreate {
    TlasCreate {
        scene: (0..scenes.min(TLAS_AUDIT_MAX_SCENES)).find(|&index| scene_lists(index) == lists),
        partition: (partition_bit != 0).then(|| partition_bit.trailing_zeros()),
        instances: data_word & 0x3FF_FFFF,
        flags: data_word >> 26,
    }
}

unsafe extern "C" fn tlas_audit_before(registers: *mut Regs) {
    let seen = TLAS_AUDIT_SEEN.fetch_add(1, Ordering::Relaxed);
    let Some(&(base, a)) = TLAS_AUDIT_AT.get().filter(|_| seen < TLAS_AUDIT_CALLS) else {
        return;
    };
    let create = unsafe {
        let registers = &*registers;
        let descriptor = registers.rcx as usize;
        let scenes = ((base + a.scene_count) as *const u32).read();
        tlas_create(
            ((descriptor + 0x10) as *const u32).read_unaligned(),
            ((descriptor + 0x18) as *const u64).read_unaligned(),
            registers.rdx,
            scenes,
            |i| {
                ((base + a.scenes + i as usize * a.scene_stride + a.scene_partitions) as *const u64)
                    .read_unaligned()
            },
        )
    };
    tracing::info!(
        call = seen,
        scene = ?create.scene,
        partition = ?create.partition,
        instances = create.instances,
        flags = format_args!("{:#x}", create.flags),
        "TLAS audit: title TLAS create"
    );
}

/// `VELO_TLAS_AUDIT=1`: logs the title's first TLAS creates (scene, partition, instance count, flags). Call before the title runs.
pub fn tlas_audit(blake3_hex: &str, base: usize) {
    if !parse_opt_in(env::var("VELO_TLAS_AUDIT").ok().as_deref()) {
        return;
    }
    let Some(a) = hooks::hooks(blake3_hex).and_then(|value| value.tlas_audit) else {
        tracing::warn!("hook: none for this build (TLAS audit)");
        return;
    };
    if TLAS_AUDIT_AT.set((base, a)).is_err() {
        return;
    }
    match unsafe { callhook::redirect_call(base + a.site, base + a.create, tlas_audit_before) } {
        Ok(()) => tracing::info!(
            "hook: TLAS audit on the title's first {TLAS_AUDIT_CALLS} TLAS creates (title+{:#x})",
            a.site
        ),
        Err(e) => tracing::warn!("hook: TLAS audit at title+{:#x} not placed: {e}", a.site),
    }
}

/// Mip streaming's decisions as they were, for the diagnostics counts
/// (`velo_gpu::texevents::mips`): add entry, eligible,
/// records' expiry, handle release, record init, owner band (the swap-in's
/// count is taken by its replacement, `crate::mips`).
#[cfg(feature = "diagnostics")]
static MIP_COUNTS: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];

/// # Safety
/// Slot `i` of [`MIP_COUNTS`] holds the function as it was, of type `F`.
#[cfg(feature = "diagnostics")]
unsafe fn mip_original<F: Copy>(number: usize) -> F {
    let location = MIP_COUNTS[number].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { mem::transmute_copy(&location) }
}

/// In place of `tex_mip_job_add_entry_q(job, texinfo, target, prio)`:
/// four register arguments, nothing read above its return address; `rax`
/// (0 added, 1 the job's pages, 2 its ring) passed back.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_add_entry(task: u64, texinfo: u64, target: u64, priority: u64) -> u64 {
    use velo_hle::texevents::mips;
    // SAFETY: the function as it was (`mip_counts`).
    let initial: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(0) };
    let queued = mips::queued(texinfo as usize);
    let outcome = initial(task, texinfo, target, priority);
    mips::asked(texinfo as usize, target as u8, queued, outcome as u32);
    outcome
}

/// In place of `tex_mip_request_eligible_q(class, slot, job, target,
/// force)`: the fifth argument is on the stack and is passed on there;
/// the result is al.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_eligible(class: u64, slot: u64, task: u64, target: u64, force: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let initial: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(1) };
    let result = initial(class, slot, task, target, force);
    velo_hle::texevents::mips::eligible(
        class as u32,
        slot as u16,
        task as usize,
        target as u8,
        force as u8 != 0,
        result as u8 != 0,
    );
    result
}

/// In place of `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`.
extern "system" fn mip_lower_caps(stored: u64, shortfall: u64, low: u64, high: u64) -> u64 {
    let location = LOWER_CAPS_ORIGINAL.load(Ordering::Acquire);
    // SAFETY: the installed detour supplied the original function at this address.
    let initial: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { mem::transmute(location) };
    pager::note_lower_caps(shortfall);
    #[cfg(feature = "diagnostics")]
    let read = || {
        if stored == 0 {
            return 0;
        }
        // SAFETY: the title's i64 the function adds to, alive through its call.
        unsafe { (stored as *const i64).read_unaligned() }
    };
    #[cfg(feature = "diagnostics")]
    let earlier = read();
    let result = initial(stored, shortfall, low, high);
    #[cfg(feature = "diagnostics")]
    velo_hle::texevents::mips::lowered(shortfall as i64, read().wrapping_sub(earlier));
    result
}

static LOWER_CAPS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// Observe streaming-cap requests on title builds with a verified entry point.
pub fn mip_lower_caps_observe(blake3_hex: &str, base: usize) {
    if !cfg!(feature = "diagnostics") && !pager::vram_telemetry_enabled() {
        return;
    }
    let Some(m) = hooks::hooks(blake3_hex).and_then(|value| value.mip_counts) else {
        return;
    };
    let this_lower_capabilities = &m.lower_caps;
    // SAFETY: this entry is for the exact mapped image, before its threads run.
    match unsafe {
        velo_loader::detour(
            base + this_lower_capabilities.rva,
            this_lower_capabilities.entry,
            this_lower_capabilities.rip_relative,
            mip_lower_caps as *const () as usize,
            &LOWER_CAPS_ORIGINAL,
        )
    } {
        Ok(()) => pager::lower_caps_hooked(),
        Err(error) => {
            tracing::debug!(%error, "hook: the streaming-cap observation entry could not be placed")
        }
    }
}

/// In place of `tex_stream_records_expire_q(map)`: the thread marked while
/// it runs.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_expire(mapping: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let initial: extern "system" fn(u64) -> u64 = unsafe { mip_original(2) };
    velo_hle::texevents::mips::expiring(true);
    let result = initial(mapping);
    velo_hle::texevents::mips::expiring(false);
    result
}

/// In place of `tex_stream_handle_release(&handle)`: a live handle counted
/// before the call (which clears it).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_release(raw_handle: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let initial: extern "system" fn(u64) -> u64 = unsafe { mip_original(3) };
    // SAFETY: the title's handle dword, alive through its own call.
    if raw_handle != 0 && unsafe { (raw_handle as *const u32).read_unaligned() } & 0x1FFF_FFFF != 0
    {
        velo_hle::texevents::mips::released();
    }
    initial(raw_handle)
}

/// In place of `tex_stream_record_init_q`: seven arguments, the last three
/// on the stack (the sixth a float, passed on by its bits).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_record_init(
    number: u64,
    this_number: u64,
    inner_number: u64,
    d: u64,
    e: u64,
    f: u64,
    g: u64,
) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let initial: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 =
        unsafe { mip_original(4) };
    velo_hle::texevents::mips::record_made();
    initial(number, this_number, inner_number, d, e, f, g)
}

/// In place of `tex_stream_owner_set_band(owner, band)`: the owner's band
/// (+13 bits 4-6) read before the call.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_set_band(holder: u64, band: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let initial: extern "system" fn(u64, u64) -> u64 = unsafe { mip_original(5) };
    // SAFETY: the title's owner, alive through its own call.
    let previous = if holder != 0 {
        (unsafe { (holder as *const u8).add(13).read() } >> 4) & 7
    } else {
        4
    };
    velo_hle::texevents::mips::band_set(previous, band as u8);
    initial(holder, band)
}

/// Diagnostics builds: detours mip streaming's decisions and the stream
/// records' life in the image at `base`, if it is a build we have them
/// for, for the counts that follow each mip slot and the stream memory's
/// state (`velo_gpu::texevents::mips`). Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn mip_counts(blake3_hex: &str, base: usize) {
    let Some(m) = hooks::hooks(blake3_hex).and_then(|value| value.mip_counts) else {
        tracing::debug!("hook: none for this build (mip counts): mip slots are not followed");
        return;
    };
    velo_hle::texevents::mips::hooked(velo_hle::texevents::mips::Globals {
        slots: base + m.slots,
        classes: base + m.classes,
        limits: base + m.limits,
        starved: base + m.starved,
        pressure: base + m.pressure,
        reserve: base + m.reserve,
        used: base + m.used,
        budget: base + m.budget,
        step: base + m.step,
        view: base + m.view,
        scales: base + m.scales,
        mip_bias: base + m.mip_bias,
        motion: base + m.motion,
    });
    let detours: [(&str, &velo_game::hooks::Function, usize); 6] = [
        (
            "tex_mip_job_add_entry_q",
            &m.add_entry,
            mip_add_entry as *const () as usize,
        ),
        (
            "tex_mip_request_eligible_q",
            &m.eligible,
            mip_eligible as *const () as usize,
        ),
        (
            "tex_stream_records_expire_q",
            &m.expire,
            mip_expire as *const () as usize,
        ),
        (
            "tex_stream_handle_release",
            &m.release,
            mip_release as *const () as usize,
        ),
        (
            "tex_stream_record_init_q",
            &m.record_init,
            mip_record_init as *const () as usize,
        ),
        (
            "tex_stream_owner_set_band",
            &m.set_band,
            mip_set_band as *const () as usize,
        ),
    ];
    for (index, (name, f, hook)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe {
            velo_loader::detour(
                base + f.rva,
                f.entry,
                f.rip_relative,
                hook,
                &MIP_COUNTS[index],
            )
        } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (mip counts)", f.rva),
            Err(e) => tracing::debug!(
                "hook: {name} at title+{:#x} not placed: {e} (mip counts)",
                f.rva
            ),
        }
    }
}

/// `tex_bink_writeback_frame_planes` as it was, and where its player's
/// fields are (`velo_game::hooks::VideoPlanes`).
static WRITEBACK: AtomicUsize = AtomicUsize::new(0);
static VIDEO_FIELDS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];

/// In place of `tex_bink_writeback_frame_planes(player)`: the function
/// itself (it only writes cache lines back), then, as it decides, the
/// present planes of the set just decoded are told to the texture events
/// (`velo_gpu::texevents::video_written`) with their window-A pointers,
/// or why it did nothing. Wrapped: one argument in rcx, nothing read above
/// its return address; the other argument registers are passed on as they
/// come and `rax` is passed back.
extern "system" fn planes_written_back(
    player: u64,
    number: u64,
    this_number: u64,
    inner_number: u64,
) -> u64 {
    use velo_hle::texevents::VideoSkip;
    // SAFETY: the function as it was.
    let initial: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { mem::transmute(WRITEBACK.load(Ordering::Acquire)) };
    let result = initial(player, number, this_number, inner_number);
    let field = |i: usize| VIDEO_FIELDS[i].load(Ordering::Relaxed);
    let [
        no_textures_at,
        state_at,
        playing,
        set_at,
        sets_at,
        set_stride,
        plane_stride,
        sets,
        planes,
    ] = array::from_fn(field);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    // SAFETY: the player the title passed, alive through its own call; the
    // offsets are the build's (`VideoPlanes`).
    let (no_textures, current_state) =
        unsafe { (p.add(no_textures_at).read(), p.add(state_at).read()) };
    if no_textures != 0 {
        texevents::video_skipped(VideoSkip::NoTextures);
        return result;
    }
    if usize::from(current_state) != playing {
        texevents::video_skipped(VideoSkip::NotPlaying);
        return result;
    }
    // SAFETY: as above.
    let unaligned = unsafe { p.add(set_at).cast::<u32>().read_unaligned() };
    if unaligned as usize >= sets {
        texevents::video_skipped(VideoSkip::SetIndex);
        return result;
    }
    let mut stack_present = [(0u32, 0usize); 8];
    let mut heap_present = Vec::new();
    let mut total = 0usize;
    for plane in 0..planes.min(64) {
        // SAFETY: as above: the set's planes, 16 bytes each.
        let (buffer, allocate) = unsafe {
            let location = p.add(sets_at + set_stride * unaligned as usize + plane_stride * plane);
            (
                location.cast::<u64>().read_unaligned(),
                location.add(8).cast::<u32>().read_unaligned(),
            )
        };
        if allocate != 0 && buffer != 0 {
            let record = (plane as u32, buffer as usize);
            if total < stack_present.len() {
                stack_present[total] = record;
                total += 1;
            } else {
                if heap_present.is_empty() {
                    heap_present.extend_from_slice(&stack_present);
                }
                heap_present.push(record);
            }
        }
    }
    let slice = if heap_present.is_empty() {
        &stack_present[..total]
    } else {
        &heap_present
    };
    texevents::video_written(pager_windows(), player as usize, unaligned, slice);
    result
}

/// Detours the video player's write-back of a decoded frame's planes in
/// the image at `base`, if it is a build we have it for and the pager's
/// windows are known (`streamed_final` placed its detours: the plane
/// pointers are window-A addresses): each plane of the set just decoded
/// goes up whole into the host textures at its window-B address
/// (`velo_gpu::texevents`). Call after `streamed_final`, before the
/// title runs.
pub fn video_planes(blake3_hex: &str, base: usize) {
    let Some(v) = hooks::hooks(blake3_hex).and_then(|this_value| this_value.video_planes) else {
        tracing::warn!(
            "hook: none for this build (video planes): video planes get no statement of their write-back (texture events)"
        );
        return;
    };
    if WINDOW_GLOBALS[0].load(Ordering::Relaxed) == 0 {
        tracing::warn!(
            "hook: tex_bink_writeback_frame_planes not placed: the pager's windows are not known; video \
             planes get no statement of their write-back (texture events)"
        );
        return;
    }
    let fields = [
        v.no_textures_at,
        v.state_at,
        usize::from(v.playing),
        v.set_at,
        v.sets_at,
        v.set_stride,
        v.plane_stride,
        v.sets as usize,
        v.planes as usize,
    ];
    for (slot, value) in VIDEO_FIELDS.iter().zip(fields) {
        slot.store(value, Ordering::Relaxed);
    }
    let f = &v.writeback;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        velo_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            planes_written_back as *const () as usize,
            &WRITEBACK,
        )
    } {
        Ok(()) => tracing::debug!(
            "hook: tex_bink_writeback_frame_planes at title+{:#x} (texture events)",
            f.rva
        ),
        Err(e) => tracing::warn!(
            "hook: tex_bink_writeback_frame_planes at title+{:#x} not placed: {e}; video planes get no \
             statement of their write-back (texture events)",
            f.rva
        ),
    }
}

/// TEMPORARY (phone audio): `aud_speech_line_play_q` and the two speech
/// prepares as they were.
#[cfg(feature = "diagnostics")]
static LINE_PLAY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_SOUND: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_WITH_DSP: AtomicUsize = AtomicUsize::new(0);

/// A title string of at most 96 bytes, or `-` for a null pointer.
#[cfg(feature = "diagnostics")]
fn title_str(location: usize) -> String {
    if location == 0 {
        return "-".into();
    }
    // SAFETY: a string the title reads in the same function.
    let raw_bytes = (0..96)
        .map(|index| unsafe { ((location + index) as *const u8).read() })
        .take_while(|&item| item != 0);
    String::from_utf8_lossy(&raw_bytes.collect::<Vec<_>>()).into_owned()
}

/// In place of `aud_speech_line_play_q(line, params)`: the function, and a
/// line naming the line, its volume type and route, the player index the
/// route set, the result and the speech sound and owner it made, which the
/// prepare lines name.
#[cfg(feature = "diagnostics")]
extern "system" fn speech_line_play(text_line: usize, parameters: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize) -> u64 =
        unsafe { mem::transmute(LINE_PLAY.load(Ordering::Acquire)) };
    // SAFETY: the title's line and its sound parameters, which the function reads.
    let ((context, other, kind), route, player) = unsafe {
        let descriptor = ((text_line + 48) as *const usize).read();
        let names = if descriptor == 0 {
            ("-".to_string(), "-".to_string(), u32::MAX)
        } else {
            (
                title_str((descriptor as *const usize).read()),
                title_str(((descriptor + 8) as *const usize).read()),
                ((descriptor + 16) as *const u32).read(),
            )
        };
        (
            names,
            ((parameters + 96) as *const u32).read(),
            ((parameters + 404) as *const u8).read(),
        )
    };
    let result = initial(text_line, parameters);
    // SAFETY: as above; the sound the function stored, live unless its state is 6.
    let (sound, owner) = unsafe {
        let sound = ((text_line + 24) as *const usize).read();
        let alive = sound != 0 && ((sound + 532) as *const u32).read() != 6;
        (
            sound,
            if alive {
                ((sound + 456) as *const usize).read()
            } else {
                0
            },
        )
    };
    tracing::debug!(
        %context,
        %other,
        volume_type = kind,
        route = format_args!("{route:#010x}"),
        player,
        played = result as u8,
        sound = format_args!("{sound:#x}"),
        owner = format_args!("{owner:#x}"),
        "speech line"
    );
    result
}

/// The last result each speech owner's prepare gave, by function.
#[cfg(feature = "diagnostics")]
fn speech_prepared(which: &'static str, owner: usize, slot: usize, result: u32) {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<(&'static str, usize), u32>>> =
        std::sync::Mutex::new(None);
    let mut latest = LAST.lock().unwrap_or_else(|error| error.into_inner());
    let before = latest
        .get_or_insert_with(Default::default)
        .insert((which, owner), result);
    if before != Some(result) {
        tracing::debug!(
            owner = format_args!("{owner:#x}"),
            slot = format_args!("{slot:#x}"),
            before = ?before,
            result,
            "speech {which}: result changed (0 ready, 1 pending, 2 failed)"
        );
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_sound(holder: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { mem::transmute(PREPARE_SOUND.load(Ordering::Acquire)) };
    let result = initial(holder, slot, a3);
    speech_prepared("prepare", holder, slot, result as u32);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_with_dsp(holder: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let initial: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { mem::transmute(PREPARE_WITH_DSP.load(Ordering::Acquire)) };
    let result = initial(holder, slot, a3);
    speech_prepared("prepare with DSP presets", holder, slot, result as u32);
    result
}

/// TEMPORARY (phone audio): detours the title's speech line play and its
/// speech prepares, in a diagnostics build, to log what each line does.
/// Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn speech(blake3_hex: &str, base: usize) {
    let Some(s) = hooks::hooks(blake3_hex).and_then(|value| value.speech) else {
        tracing::warn!("hook: none for this build (speech): no speech lines are logged");
        return;
    };
    let hooks: [(&str, velo_game::hooks::Function, usize, &AtomicUsize); 3] = [
        (
            "aud_speech_line_play_q",
            s.line_play,
            speech_line_play as *const () as usize,
            &LINE_PLAY,
        ),
        (
            "aud_speech_prepare_sound_q",
            s.prepare_sound,
            speech_prepare_sound as *const () as usize,
            &PREPARE_SOUND,
        ),
        (
            "aud_speech_prepare_with_dsp_q",
            s.prepare_with_dsp,
            speech_prepare_with_dsp as *const () as usize,
            &PREPARE_WITH_DSP,
        ),
    ];
    for (name, f, hook, initial) in hooks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { velo_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, initial) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (speech lines)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e} (speech lines)",
                f.rva
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FENCE_WAIT_TIMEOUT_MS, fence_reached, map_upscaler_mode, physical_chunks};

    #[test]
    fn the_pager_write_back_publishes_exactly_the_physical_chunks_the_title_walks() {
        let mut mapping = vec![0u8; 16 + 24 * 6];
        mapping[0] = 2;
        mapping[1] = 3;
        let chunk = |number: usize| (0x5_0000 + 0x1_0000 * number, 0x40 * (number + 1));
        for index in 0..6 {
            let (destination, size) = chunk(index);
            let location = 16 + 24 * index;
            mapping[location..location + 8]
                .copy_from_slice(&(0xDEAD_0000u64 + index as u64).to_le_bytes());
            mapping[location + 8..location + 16]
                .copy_from_slice(&(destination as u64).to_le_bytes());
            mapping[location + 16..location + 24].copy_from_slice(&(size as u64).to_le_bytes());
        }
        assert_eq!(
            unsafe { physical_chunks(mapping.as_ptr()) },
            [chunk(2), chunk(3), chunk(4)]
        );
        mapping[1] = 0;
        assert!(unsafe { physical_chunks(mapping.as_ptr()) }.is_empty());
    }

    #[test]
    fn fence_wait_uses_the_titles_wrapping_comparison() {
        assert!(fence_reached(42, 42));
        assert!(!fence_reached(41, 42));
        assert!(fence_reached(1, u64::MAX - 1));
        assert!(fence_reached(0, (1u64 << 56) - 1));
        assert!(!fence_reached(0x0080_0000_0000_0000, 0));
    }

    #[test]
    fn fence_wait_timeout_avoids_1ms_timer_polling_and_stays_bounded() {
        const {
            assert!(FENCE_WAIT_TIMEOUT_MS >= 16);
            assert!(FENCE_WAIT_TIMEOUT_MS <= 100);
        }
    }

    #[test]
    fn map_upscaler_mode_handles_series_s_fallback_and_pc_upscaler() {
        // Without a PC upscaler answering, Series S native mode 7 falls back to TAA2 (6).
        assert_eq!(map_upscaler_mode(7, 0x40, false), 6);
        assert_eq!(map_upscaler_mode(7, 0x00, false), 6);
        assert_eq!(map_upscaler_mode(6, 0x40, false), 6);

        // With a ready PC upscaler answering, mode 6 with cap bit 0x40 maps to 7,
        // mode 6 without cap bit stays 6, and native mode 7 stays 7.
        assert_eq!(map_upscaler_mode(6, 0x40, true), 7);
        assert_eq!(map_upscaler_mode(6, 0x00, true), 6);
        assert_eq!(map_upscaler_mode(7, 0x40, true), 7);

        // Unrelated modes remain unchanged in both directions.
        for chosen_mode in [0, 1, 5, 8] {
            assert_eq!(map_upscaler_mode(chosen_mode, 0x40, false), chosen_mode);
            assert_eq!(map_upscaler_mode(chosen_mode, 0x40, true), chosen_mode);
        }
    }
}

// ---------------------------------------------------------------------------
// Scarlett spinlock, MPMC job pop, and frameheap DIV-free hooks (`VELO_TTAS_SPINFIX` / `W5-TTAS-SPINFIX`)
// ---------------------------------------------------------------------------

const TTAS_SPINFIX_OPT: &str = "VELO_TTAS_SPINFIX";
const CS_FREE_OWNER: u64 = 0xFFFF_FFFF_0000_0000;
const CS_TTAS_SPIN_CAP_DEFAULT: u32 = 1024;
/// Calibrated default on Intel hybrid / 12th-gen+ P-cores where `PAUSE`
/// stalls ~140 cycles (~2.2x AMD Zen 4/5's ~65 cycles).
const CS_TTAS_SPIN_CAP_INTEL_DEFAULT: u32 = 512;

#[inline]
fn resolve_cs_ttas_spin_cap(
    override_raw: Option<&str>,
    intel_long_pause: bool,
) -> (Option<u32>, u32) {
    let explicit = override_raw
        .and_then(|this_override_raw| this_override_raw.trim().parse::<u32>().ok())
        .filter(|&item| item <= 16_384);
    let default = if intel_long_pause {
        CS_TTAS_SPIN_CAP_INTEL_DEFAULT
    } else {
        CS_TTAS_SPIN_CAP_DEFAULT
    };
    (explicit, default)
}

#[inline]
fn cs_ttas_spin_cap() -> (Option<u32>, u32) {
    static CAP: OnceLock<(Option<u32>, u32)> = OnceLock::new();
    *CAP.get_or_init(|| {
        resolve_cs_ttas_spin_cap(
            env::var("VELO_TTAS_SPIN_CAP").ok().as_deref(),
            velo_core::thread_policy::is_intel_long_pause_cpu(),
        )
    })
}
const MPMC_RING_MASK: u32 = 0x7FF;
const MPMC_RING_STRIDE: u32 = 0x800;

// Initialized once before any title entry is patched. Only the installer
// needs the duplicate-install guard.
static SPIN_CLAIMED: AtomicBool = AtomicBool::new(false);
static TLS_INDEX: AtomicU32 = AtomicU32::new(u32::MAX);
static TID_OFFSET: AtomicUsize = AtomicUsize::new(0);
static GET_TID: AtomicUsize = AtomicUsize::new(0);
static SLOW_WAIT: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_ALIGN_TABLE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BIAS: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BASE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BUFFERS: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_STATE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_BUFFER_STRIDE: AtomicUsize = AtomicUsize::new(0);
static FRAMEHEAP_ALLOC_ORIG: AtomicUsize = AtomicUsize::new(0);

fn ttas_spinfix_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let parse_opt = |name: &str| -> Option<bool> {
            let variable_result = env::var(name).ok()?;
            match variable_result.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "off" | "no" => Some(false),
                "1" | "true" | "on" | "yes" => Some(true),
                _ => None,
            }
        };
        parse_opt("VELO_TTAS_SPINFIX")
            .or_else(|| parse_opt("W5-TTAS-SPINFIX"))
            .unwrap_or(true)
    })
}

#[cfg(all(target_arch = "x86_64", target_os = "windows"))]
#[inline]
fn current_tls_array() -> usize {
    let array: usize;
    // SAFETY: reads ThreadLocalStoragePointer from Win64 TEB `gs:[0x58]`.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly)) };
    array
}

#[cfg(not(all(target_arch = "x86_64", target_os = "windows")))]
#[inline]
fn current_tls_array() -> usize {
    0
}

#[cold]
#[inline(never)]
fn fetch_title_tid(slot: *mut u32, thunk: &AtomicUsize) -> u32 {
    // SAFETY: the installer publishes the title's thread ID thunk and
    // only a mapped, thread-local cache field is passed for writeback.
    let get_thread_id: extern "system" fn() -> u32 =
        unsafe { mem::transmute(thunk.load(Ordering::Relaxed)) };
    let thread_id = get_thread_id();
    if !slot.is_null() {
        unsafe { slot.write(thread_id) };
    }
    thread_id
}

#[inline(always)]
fn resolve_title_tid(
    index: u32,
    array: impl FnOnce() -> usize,
    displacement: &AtomicUsize,
    thunk: &AtomicUsize,
) -> u32 {
    if index != u32::MAX {
        let tls = array();
        if tls != 0 {
            // SAFETY: the OS-assigned title TLS index selects this thread's block.
            let block = unsafe { *((tls as *const usize).add(index as usize)) };
            if block != 0 {
                let slot = (block + displacement.load(Ordering::Relaxed)) as *mut u32;
                let cached = unsafe { slot.read() };
                if cached != u32::MAX {
                    return cached;
                }
                return fetch_title_tid(slot, thunk);
            }
        }
    }
    fetch_title_tid(ptr::null_mut(), thunk)
}

#[inline(always)]
fn try_cs(lock: usize, thread_id: u32) -> Result<(), u64> {
    // SAFETY: the guest token is aligned and only the owner writes depth.
    let holder = unsafe { &*(lock as *const AtomicU64) };
    let depth = (lock + 0x10) as *mut u32;
    let visited = holder.load(Ordering::Relaxed);
    if (visited >> 32) as u32 == thread_id {
        unsafe { depth.write(depth.read().wrapping_add(1)) };
        return Ok(());
    }
    if visited != CS_FREE_OWNER {
        return Err(visited);
    }
    holder.compare_exchange(
        CS_FREE_OWNER,
        ((thread_id as u64) << 32) | 1,
        Ordering::Acquire,
        Ordering::Relaxed,
    )?;
    unsafe { depth.write(1) };
    Ok(())
}

#[inline(always)]
fn acquire_critical_section_ttas(
    lock: usize,
    thread_id: u32,
    slow_wait: impl FnMut(usize, u32, u64) -> u64,
) {
    if let Err(observed) = try_cs(lock, thread_id) {
        contended(lock, thread_id, observed, slow_wait);
    }
}

#[cold]
#[inline(never)]
fn contended(
    lock: usize,
    thread_id: u32,
    mut observed: u64,
    mut slow_wait: impl FnMut(usize, u32, u64) -> u64,
) {
    let owner_word = unsafe { &*(lock as *const AtomicU64) };
    let recursion = (lock + 0x10) as *mut u32;
    let spin_cap = unsafe { *((lock + 0x1c) as *const u32) };
    let desired = ((thread_id as u64) << 32) | 1;
    let (limit, default_cap) = cs_ttas_spin_cap();
    let existing = spin_cap.min(limit.unwrap_or(default_cap));
    let floor = spin_floor::budget(spin_cap).min(limit.unwrap_or(u32::MAX));
    let mut rem = existing.max(floor);
    let mut backoff = 1u32;
    while rem > 0 {
        if observed == CS_FREE_OWNER {
            match owner_word.compare_exchange_weak(
                CS_FREE_OWNER,
                desired,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    // SAFETY: lock just acquired by this thread.
                    unsafe { *recursion = 1 };
                    return;
                }
                Err(error) => observed = error,
            }
        } else {
            for _ in 0..backoff {
                hint::spin_loop();
            }
            if backoff < 4 {
                backoff <<= 1;
            }
            observed = owner_word.load(Ordering::Relaxed);
            rem -= 1;
        }
    }

    loop {
        while observed != CS_FREE_OWNER {
            let waited = slow_wait(lock, thread_id, observed);
            if (waited as u8) != 0 {
                return;
            }
            observed = owner_word.load(Ordering::Relaxed);
        }
        match owner_word.compare_exchange(
            CS_FREE_OWNER,
            desired,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => {
                // SAFETY: lock just acquired by this thread.
                unsafe { *recursion = 1 };
                return;
            }
            Err(error) => observed = error,
        }
    }
}

extern "system" fn critical_lock_hook(lock: usize) {
    let thread_id = resolve_title_tid(
        TLS_INDEX.load(Ordering::Acquire),
        current_tls_array,
        &TID_OFFSET,
        &GET_TID,
    );
    acquire_critical_section_ttas(lock, thread_id, |l, t, obs| {
        // SAFETY: verified title slow waiter returns completion in AL.
        let slow_wait: extern "system" fn(usize, u32, u64) -> u64 =
            unsafe { mem::transmute(SLOW_WAIT.load(Ordering::Relaxed)) };
        slow_wait(l, t, obs)
    });
}

/// Bounded 2048-slot Vyukov MPMC queue pop matching `0x4D9DA60`, adding `PAUSE` on contention retries.
#[inline]
extern "system" fn mpmc_pop_hook(queue: usize) -> u64 {
    // SAFETY: `queue` layout verified at `0x4D9DA60`.
    let dequeue_position = unsafe { &*((queue + 0x04) as *const AtomicU32) };
    let seqs = (queue + 0x08) as *const AtomicU32;
    let items = (queue + 0x2008) as *const u64;

    let mut position = dequeue_position.load(Ordering::Relaxed);
    loop {
        let index = (position & MPMC_RING_MASK) as usize;
        // SAFETY: `idx < 2048`.
        let sequence_cell = unsafe { &*seqs.add(index) };
        let expected = position.wrapping_add(1);
        let sequence = sequence_cell.load(Ordering::Acquire);
        let difference = sequence.wrapping_sub(expected) as i32;
        if difference == 0 {
            match dequeue_position.compare_exchange_weak(
                position,
                expected,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    // SAFETY: slot `idx` is exclusively claimed by this consumer until `seq_cell` store.
                    let item = unsafe { *items.add(index) };
                    sequence_cell.store(position.wrapping_add(MPMC_RING_STRIDE), Ordering::Release);
                    return item;
                }
                Err(new_position) => {
                    hint::spin_loop();
                    position = new_position;
                }
            }
        } else if difference < 0 {
            return 0;
        } else {
            hint::spin_loop();
            position = dequeue_position.load(Ordering::Relaxed);
        }
    }
}

#[inline]
fn binary_gcd_u64(mut u: u64, mut number: u64) -> u64 {
    if u == 0 {
        return number;
    }
    if number == 0 {
        return u;
    }
    let shift = (u | number).trailing_zeros();
    u >>= u.trailing_zeros();
    loop {
        number >>= number.trailing_zeros();
        if u > number {
            mem::swap(&mut u, &mut number);
        }
        number -= u;
        if number == 0 {
            return u << shift;
        }
    }
}

#[inline]
fn frameheap_lcm_exact(table_align: u64, caller_align: u64) -> Option<u64> {
    if table_align == 0 || caller_align == 0 {
        return None;
    }
    if table_align.is_power_of_two()
        && caller_align.is_power_of_two()
        && (table_align.trailing_zeros() + caller_align.trailing_zeros() < 64)
    {
        return Some(table_align.max(caller_align));
    }
    if table_align == 0x30 && caller_align.is_power_of_two() && caller_align <= (1u64 << 57) {
        return Some(if caller_align <= 16 {
            0x30
        } else {
            caller_align * 3
        });
    }
    let binary_gcd_u64_result = binary_gcd_u64(table_align, caller_align);
    let lcm = table_align.wrapping_mul(caller_align) / binary_gcd_u64_result;
    (lcm != 0).then_some(lcm)
}

#[inline]
fn rem_fast_u64(x: u64, alignment: u64) -> u64 {
    if alignment.is_power_of_two() {
        x & (alignment - 1)
    } else if alignment == 0x30 {
        x % 0x30
    } else if alignment == 0x60 {
        x % 0x60
    } else if alignment == 0xC0 {
        x % 0xC0
    } else {
        x % alignment
    }
}

#[inline]
fn frameheap_align_up_exact(off: u64, delta: u64, alignment: u64) -> u64 {
    let running_sum = delta.wrapping_add(off);
    if rem_fast_u64(running_sum, alignment) == 0 {
        off
    } else {
        let wrapping_sub_result = alignment.wrapping_add(running_sum).wrapping_sub(1);
        let result = alignment.wrapping_add(off).wrapping_sub(1);
        result.wrapping_sub(rem_fast_u64(wrapping_sub_result, alignment))
    }
}

#[inline]
fn frameheap_align_down_exact(off: u64, delta: u64, alignment: u64) -> u64 {
    let running_sum = delta.wrapping_add(off);
    off.wrapping_sub(rem_fast_u64(running_sum, alignment))
}

#[inline]
fn frameheap_bump_cas(
    state_slot: &AtomicU64,
    size32: u32,
    is_reverse: bool,
    delta: u64,
    lcm: u64,
) -> Option<u32> {
    let mut current_state = state_slot.load(Ordering::Relaxed);
    if !is_reverse {
        loop {
            let low32 = current_state as u32 as u64;
            let high32 = (current_state >> 32) as u32;
            let aligned = frameheap_align_up_exact(low32, delta, lcm) as u32;
            let finish = aligned.wrapping_add(size32);
            if (finish as i32) > (high32 as i32) {
                return None;
            }
            let following = (finish as i32 as i64 as u64) | (current_state & 0xFFFF_FFFF_0000_0000);
            match state_slot.compare_exchange_weak(
                current_state,
                following,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(aligned),
                Err(error) => {
                    hint::spin_loop();
                    current_state = error;
                }
            }
        }
    } else {
        loop {
            let top = ((current_state >> 32) as u32).wrapping_sub(size32) & 0xFFFF_FF80;
            let aligned = frameheap_align_down_exact(top as u64, delta, lcm) as u32;
            if (current_state as i32) > (aligned as i32) {
                return None;
            }
            let following = (current_state as i32 as i64 as u64) | ((aligned as u64) << 32);
            match state_slot.compare_exchange_weak(
                current_state,
                following,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(aligned),
                Err(error) => {
                    hint::spin_loop();
                    current_state = error;
                }
            }
        }
    }
}

#[cold]
#[inline(never)]
fn frameheap_fallback(size: u64, reverse: u64, class: u64, alignment: u64, heap: u64) -> u64 {
    let trampoline = FRAMEHEAP_ALLOC_ORIG.load(Ordering::Acquire);
    assert_ne!(trampoline, 0, "missing frameheap trampoline");
    // SAFETY: installed before title execution with the stock five-argument ABI.
    let initial: extern "system" fn(u64, u64, u64, u64, u64) -> u64 =
        unsafe { mem::transmute(trampoline) };
    initial(size, reverse, class, alignment, heap)
}

extern "system" fn frameheap_alloc_hook(
    size: u64,
    is_reverse: u64,
    class_index: u64,
    caller_align: u64,
    heap_index: u64,
) -> u64 {
    let class = (class_index as u32) as usize;
    // SAFETY: `frameheap_align_table` holds `u64` alignment entries indexed by `class_idx`.
    let table_align =
        unsafe { *((FRAMEHEAP_ALIGN_TABLE.load(Ordering::Relaxed) + class * 8) as *const u64) };
    let Some(lcm) = frameheap_lcm_exact(table_align, caller_align) else {
        return frameheap_fallback(size, is_reverse, class_index, caller_align, heap_index);
    };

    let heap = (heap_index as u32) as usize;
    // SAFETY: `g_frameheap` arrays are indexed by `heap_idx` (`u32`).
    let (delta, heap_base, state_slot) = unsafe {
        let bias = *((FRAMEHEAP_BIAS.load(Ordering::Relaxed) + heap * 4) as *const u32) as u64;
        let heap_base = *((FRAMEHEAP_BASE.load(Ordering::Relaxed) + heap * 8) as *const u64);
        let buffer_base = *((FRAMEHEAP_BUFFERS.load(Ordering::Relaxed)
            + heap * FRAMEHEAP_BUFFER_STRIDE.load(Ordering::Relaxed))
            as *const u64);
        let state_slot =
            &*((FRAMEHEAP_STATE.load(Ordering::Relaxed) + heap * 8) as *const AtomicU64);
        (
            bias.wrapping_add(heap_base).wrapping_sub(buffer_base),
            heap_base,
            state_slot,
        )
    };

    match frameheap_bump_cas(state_slot, size as u32, (is_reverse as u8) != 0, delta, lcm) {
        Some(displacement) => (displacement as u64).wrapping_add(heap_base),
        None => frameheap_fallback(size, is_reverse, class_index, caller_align, heap_index),
    }
}

/// Install the host spin fixes before recomp. Set `VELO_TTAS_SPINFIX=0` to opt out.
pub fn spin_fixes(blake3_hex: &str, base: usize) {
    if !ttas_spinfix_enabled() {
        return;
    }
    let Some(fixes) = hooks::hooks(blake3_hex).and_then(|value| value.spin_fixes) else {
        tracing::warn!("hook: none for this build ({TTAS_SPINFIX_OPT})");
        return;
    };
    if SPIN_CLAIMED
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        tracing::warn!("hook: {TTAS_SPINFIX_OPT} already initialized");
        return;
    }
    TID_OFFSET.store(fixes.tls_tid_at, Ordering::Relaxed);
    GET_TID.store(base + fixes.get_current_tid, Ordering::Relaxed);
    SLOW_WAIT.store(base + fixes.critical_slow_wait, Ordering::Relaxed);
    FRAMEHEAP_ALIGN_TABLE.store(base + fixes.frameheap_align_table, Ordering::Relaxed);
    FRAMEHEAP_BIAS.store(base + fixes.frameheap_bias, Ordering::Relaxed);
    FRAMEHEAP_BASE.store(base + fixes.frameheap_base, Ordering::Relaxed);
    FRAMEHEAP_BUFFERS.store(base + fixes.frameheap_buffers, Ordering::Relaxed);
    FRAMEHEAP_STATE.store(base + fixes.frameheap_state, Ordering::Relaxed);
    FRAMEHEAP_BUFFER_STRIDE.store(fixes.frameheap_buffer_stride, Ordering::Relaxed);
    TLS_INDEX.store(
        velo_loader::title_tls_index().unwrap_or(u32::MAX),
        Ordering::Release,
    );

    // SAFETY: known mapped image, before title execution. State is published above.
    let [lock_ok, mpmc_ok, heap_ok] =
        unsafe { install_spin_sites(base, &fixes, &FRAMEHEAP_ALLOC_ORIG) };
    match (&lock_ok, &mpmc_ok, &heap_ok) {
        (Ok(()), Ok(()), Ok(())) => tracing::info!(
            "hook: {TTAS_SPINFIX_OPT} active (0x{:x} TTAS lock, 0x{:x} MPMC pause, 0x{:x} DIV-free frameheap)",
            fixes.critical_lock.rva,
            fixes.mpmc_pop.rva,
            fixes.frameheap_alloc.rva
        ),
        _ => tracing::warn!(
            "hook: {TTAS_SPINFIX_OPT} partial status: lock={lock_ok:?}, mpmc={mpmc_ok:?}, frameheap={heap_ok:?}"
        ),
    }
}

/// Each loader call compares its own exact entry bytes before writing. A mismatch
/// returns OtherCode for that site and leaves the other two independent.
///
/// # Safety
/// The three sites must be mapped and idle. Publish the hook state and the
/// frameheap trampoline slot before allowing any title code to run.
unsafe fn install_spin_sites(
    base: usize,
    fixes: &SpinFixes,
    initial: &AtomicUsize,
) -> [Result<(), DetourError>; 3] {
    // SAFETY: mapped title sites with matching hook signatures, as required above.
    unsafe {
        [
            velo_loader::replace(
                base + fixes.critical_lock.rva,
                fixes.critical_lock.entry,
                critical_lock_hook as *const () as usize,
            ),
            velo_loader::replace(
                base + fixes.mpmc_pop.rva,
                fixes.mpmc_pop.entry,
                mpmc_pop_hook as *const () as usize,
            ),
            velo_loader::detour(
                base + fixes.frameheap_alloc.rva,
                fixes.frameheap_alloc.entry,
                fixes.frameheap_alloc.rip_relative,
                frameheap_alloc_hook as *const () as usize,
                initial,
            ),
        ]
    }
}

#[cfg(test)]
mod lc2_plus_ours_tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64};

    #[test]
    fn missing_title_tls_uses_the_thread_id_thunk() {
        extern "system" fn get_tid() -> u32 {
            731
        }
        assert_eq!(velo_loader::title_tls_index(), None);
        assert_eq!(title_tls_block(), None);
        let fixes = velo_game::hooks::hooks(RETAIL_BUILD)
            .unwrap()
            .spin_fixes
            .unwrap();
        let base = get_tid as *const () as usize - fixes.get_current_tid;
        let get = AtomicUsize::new(base + fixes.get_current_tid);
        let displacement = AtomicUsize::new(4);
        assert_eq!(
            resolve_title_tid(u32::MAX, || unreachable!(), &displacement, &get),
            731
        );
        assert_eq!(resolve_title_tid(1, || 0, &displacement, &get), 731);
        let mut block = [0, u32::MAX];
        let array = [0, block.as_mut_ptr() as usize];
        let read =
            |index| resolve_title_tid(index, || array.as_ptr() as usize, &displacement, &get);
        assert_eq!(read(0), 731);
        assert_eq!(read(1), 731);
        assert_eq!(block[1], 731);
        block[1] = 99;
        assert_eq!(read(1), 99);
        assert_eq!(block[1], 99);
    }

    #[test]
    fn disabled_futex_and_heap_fallback_forward_original_arguments() {
        const CHILD: &str = "VELO_TEST_FALLBACK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .env("VELO_JOB_FUTEX", "0")
                .env("VELO_SYSDEP_WAIT_MODE", "event")
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{out:?}"
            );
            return;
        }

        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        extern "system" fn guest_wait(raw_handle: usize) {
            unsafe { WaitForSingleObject(raw_handle as _, 0) };
        }
        worker_events::init(true);
        assert!(!worker_events::active());
        let raw_handle = unsafe { CreateEventW(std::ptr::null(), 0, 1, std::ptr::null()) };
        assert!(!raw_handle.is_null());
        let slot = [0usize, 0, 0, raw_handle as usize];
        SYSDEP_BASE.store(
            guest_wait as *const () as usize - 0x1784d0,
            Ordering::Release,
        );
        sysdep_worker_wait(slot.as_ptr() as usize);
        unsafe {
            assert_eq!(WaitForSingleObject(raw_handle, 0), WAIT_TIMEOUT);
            CloseHandle(raw_handle);
        }

        static CALLS: AtomicU32 = AtomicU32::new(0);
        static ARGS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
        extern "system" fn original(
            number: u64,
            this_number: u64,
            inner_number: u64,
            d: u64,
            e: u64,
        ) -> u64 {
            for (argument, arg) in ARGS.iter().zip([number, this_number, inner_number, d, e]) {
                argument.store(arg, Ordering::Relaxed);
            }
            CALLS.fetch_add(1, Ordering::Relaxed);
            0xaaaa_5555_3333_0000
        }
        let table = [0u64];
        FRAMEHEAP_ALIGN_TABLE.store(table.as_ptr() as usize, Ordering::Relaxed);
        FRAMEHEAP_ALLOC_ORIG.store(original as *const () as usize, Ordering::Release);
        let arguments = [1 << 35, 2 << 35, 3 << 35, 4 << 35, 5 << 35];
        let [left, right, c, d, e] = arguments;
        assert_eq!(
            frameheap_alloc_hook(left, right, c, d, e),
            0xaaaa_5555_3333_0000
        );
        assert_eq!(CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(
            ARGS.each_ref().map(|item| item.load(Ordering::Relaxed)),
            arguments
        );
    }

    #[test]
    fn mode_one_respects_host_spin_ownership() {
        // Isolate process-global hooks and environment switches from other tests.
        const CHILD: &str = "VELO_TEST_SPIN_CHILD";
        let Ok(chosen_mode) = std::env::var(CHILD) else {
            for enabled in ["1", "0"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap()])
                    .env(CHILD, enabled)
                    .env("VELO_RECOMP", "1")
                    .env("VELO_RECOMP_SYNC", "1")
                    .env("VELO_RECOMP_ALLOC", "1")
                    .env("VELO_TTAS_SPINFIX", enabled)
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && stdout.contains("1 passed"),
                    "spin={enabled}: {stdout} {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        };

        use velo_recomp::sync::MPMC_PRIORITY_POP_RVA as PRIORITY;
        let fixes = velo_game::hooks::hooks(RETAIL_BUILD)
            .unwrap()
            .spin_fixes
            .unwrap();
        let sites = [fixes.critical_lock, fixes.mpmc_pop, fixes.frameheap_alloc];
        let mut picture = vec![0u8; fixes.mpmc_pop.rva + 4096];
        for site in sites {
            picture[site.rva..site.rva + site.entry.len()].copy_from_slice(site.entry);
        }
        // Include the longer recomp signatures, not just the host entry bytes.
        let lock = fixes.critical_lock.rva;
        let heap = fixes.frameheap_alloc.rva;
        picture[lock + 12..lock + 18].copy_from_slice(&[0x8b, 0x69, 0x1c, 0x48, 0x8b, 0x19]);
        picture[heap + 16..heap + 24]
            .copy_from_slice(&[0x89, 0xd5, 0x44, 0x89, 0xc0, 0x48, 0x8d, 0x15]);
        let caller = [
            0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x63, 0x79, 0x18, 0x48, 0x85, 0xff,
            0x78, 0x44, 0x48, 0x69, 0xdf, 0x08, 0x60, 0x00, 0x00, 0x48,
        ];
        picture[PRIORITY..PRIORITY + caller.len()].copy_from_slice(&caller);
        // SAFETY: keep this synthetic image mapped until process exit. No
        // thread runs its code. Unpopulated entries fail prologue verification.
        let picture = picture.leak();
        unsafe {
            crate::run::install_spin_and_recomp(
                RETAIL_BUILD,
                picture.as_mut_ptr() as usize,
                picture.len(),
            )
        };
        if chosen_mode == "1" {
            assert_ne!(FRAMEHEAP_ALLOC_ORIG.load(Ordering::Acquire), 0);
            for site in sites {
                assert_eq!(picture[site.rva], 0xe9);
                // Only the host loader fills the rest of each entry with traps.
                assert!(
                    picture[site.rva + 5..site.rva + site.entry.len()]
                        .iter()
                        .all(|&item| item == 0xcc)
                );
            }
            assert_eq!(&picture[PRIORITY..PRIORITY + caller.len()], &caller);
        } else {
            assert_eq!(FRAMEHEAP_ALLOC_ORIG.load(Ordering::Acquire), 0);
            // This synthetic process has no title TLS. Recomp must decline the
            // lock and heap but take priority pop. The pool test covers known TLS.
            assert_eq!(&picture[lock..lock + 12], fixes.critical_lock.entry);
            assert_eq!(&picture[heap..heap + 16], fixes.frameheap_alloc.entry);
            assert_eq!(picture[fixes.mpmc_pop.rva], fixes.mpmc_pop.entry[0]);
            assert_eq!(picture[PRIORITY], 0xe9);
        }
    }

    #[test]
    fn spin_sites_skip_only_the_mismatched_prologue() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };

        let mut fixes = velo_game::hooks::hooks(RETAIL_BUILD)
            .unwrap()
            .spin_fixes
            .unwrap();
        fixes.critical_lock.rva = 0x100;
        fixes.mpmc_pop.rva = 0x200;
        fixes.frameheap_alloc.rva = 0x300;
        let sites = [fixes.critical_lock, fixes.mpmc_pop, fixes.frameheap_alloc];
        // SAFETY: all synthetic sites fit in this private page. Never execute
        // the jumps or publish the test trampoline to the live hooks.
        unsafe {
            let page = VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
            .cast::<u8>();
            assert!(!page.is_null());
            for bad in sites {
                for site in sites {
                    std::ptr::copy_nonoverlapping(
                        site.entry.as_ptr(),
                        page.add(site.rva),
                        site.entry.len(),
                    );
                }
                *page.add(bad.rva + bad.entry.len() - 1) ^= 1;
                let initial = AtomicUsize::new(0);
                let results = install_spin_sites(page as usize, &fixes, &initial);
                for (site, result) in sites.into_iter().zip(results) {
                    if site.rva == bad.rva {
                        assert!(matches!(
                            result,
                            Err(velo_loader::DetourError::OtherCode(_))
                        ));
                        assert_eq!(*page.add(site.rva), site.entry[0]);
                    } else {
                        result.unwrap();
                        assert_eq!(*page.add(site.rva), 0xe9);
                    }
                }
                assert_eq!(
                    initial.load(Ordering::Acquire) != 0,
                    bad.rva != fixes.frameheap_alloc.rva
                );
            }
            VirtualFree(page.cast(), 0, MEM_RELEASE);
        }
    }

    #[repr(C, align(8))]
    struct MockCritSec {
        owner: AtomicU64,
        wait_sema: u64,
        recursion: u32,
        pad: [u32; 2],
        spin_cap: u32,
    }

    #[test]
    fn ttas_critical_section_recursion_and_slow_wait() {
        let mut mock_crit_sec = MockCritSec {
            owner: AtomicU64::new(CS_FREE_OWNER),
            wait_sema: 0,
            recursion: 0,
            pad: [0; 2],
            spin_cap: 16,
        };
        let address = (&raw mut mock_crit_sec) as usize;
        acquire_critical_section_ttas(address, 42, |_, _, _| unreachable!());
        assert_eq!(
            mock_crit_sec.owner.load(Ordering::Relaxed),
            (42u64 << 32) | 1
        );
        assert_eq!(mock_crit_sec.recursion, 1);
        acquire_critical_section_ttas(address, 42, |_, _, _| unreachable!());
        assert_eq!(mock_crit_sec.recursion, 2);

        mock_crit_sec
            .owner
            .store((42u64 << 32) | 0x1234, Ordering::Relaxed);
        mock_crit_sec.recursion = u32::MAX;
        assert_eq!(try_cs(address, 42), Ok(()));
        assert_eq!(mock_crit_sec.recursion, 0);
        assert_eq!(
            mock_crit_sec.owner.load(Ordering::Relaxed),
            (42u64 << 32) | 0x1234
        );

        let mut contended = MockCritSec {
            owner: AtomicU64::new((99u64 << 32) | 1),
            wait_sema: 0,
            recursion: 1,
            pad: [0; 2],
            spin_cap: 4,
        };
        let c_address = (&raw mut contended) as usize;
        let mut slow_calls = 0u32;
        acquire_critical_section_ttas(c_address, 77, |lock_pointer, thread_id, obs| {
            slow_calls += 1;
            assert_eq!(obs, (99u64 << 32) | 1);
            unsafe {
                (&*(lock_pointer as *const AtomicU64))
                    .store(((thread_id as u64) << 32) | 1, Ordering::Release);
                *((lock_pointer + 0x10) as *mut u32) = 1;
            }
            0x101
        });
        assert_eq!(slow_calls, 1);
        acquire_critical_section_ttas(c_address, 78, |_, _, _| {
            contended.owner.store(CS_FREE_OWNER, Ordering::Release);
            0x100
        });
        assert_eq!(contended.owner.load(Ordering::Relaxed), (78u64 << 32) | 1);
        assert_eq!(contended.recursion, 1);
    }

    #[test]
    fn frameheap_lcm_and_bump_cas_match_exact() {
        assert_eq!(frameheap_lcm_exact(0x10, 0x100), Some(0x100));
        assert_eq!(frameheap_lcm_exact(0x30, 0x10), Some(0x30));
        assert_eq!(frameheap_lcm_exact(0x30, 0x20), Some(0x60));
        assert_eq!(frameheap_lcm_exact(0, 0x10), None);

        let slot = AtomicU64::new((4096u64 << 32) | 0x10);
        let off = frameheap_bump_cas(&slot, 0x40, false, 0, 0x100).unwrap();
        assert_eq!(off, 0x100);
        assert_eq!(slot.load(Ordering::Relaxed) as u32, 0x140);
        assert_eq!(frameheap_bump_cas(&slot, 8192, false, 0, 0x100), None);
    }

    #[test]
    fn sharded_global_table_reentrant_same_and_distinct_shards_do_not_deadlock() {
        extern "system" fn leaf(_c: u64, number: u64) -> u64 {
            number.wrapping_add(1)
        }
        extern "system" fn nested_same_and_other(number: u64, this_number: u64) -> u64 {
            let same =
                global_table_bound_with_mode(true, this_number as usize, number, this_number, leaf);
            let another = global_table_bound_with_mode(true, 11, number, 11, leaf);
            same + another
        }
        let stored = [0u8; 128];
        GLOBAL_TABLE_WRITTEN[0].store(stored.as_ptr() as usize, Ordering::Relaxed);
        GLOBAL_TABLE_WRITTEN[1].store(62, Ordering::Relaxed);
        let call_result = global_table_bound_with_mode(true, 7, 0, 7, nested_same_and_other);
        assert_eq!(call_result, 8 + 12);
        assert_eq!(HELD_GLOBAL_SHARDS.get(), 0);
        // Builds with > 64 blocks fall back cleanly to the unsharded global lock.
        GLOBAL_TABLE_WRITTEN[1].store(128, Ordering::Relaxed);
        let r2 = global_table_bound_with_mode(true, 7, 0, 7, leaf);
        assert_eq!(r2, 8);
        GLOBAL_TABLE_WRITTEN[1].store(0, Ordering::Relaxed);
    }

    #[test]
    fn mpmc_pop_wraps_both_position_and_sequence() {
        let mut q = vec![0u64; 0x6008 / 8];
        let pointer = q.as_mut_ptr() as usize;
        unsafe {
            ((pointer + 4) as *mut u32).write(u32::MAX);
            ((pointer + 8 + 2047 * 4) as *mut u32).write(0);
            ((pointer + 0x2008 + 2047 * 8) as *mut u64).write(17);
            ((pointer + 8) as *mut u32).write(1);
            ((pointer + 0x2008) as *mut u64).write(19);
            assert_eq!(mpmc_pop_hook(pointer), 17);
            assert_eq!(((pointer + 8 + 2047 * 4) as *const u32).read(), 2047);
            assert_eq!(mpmc_pop_hook(pointer), 19);
            assert_eq!(mpmc_pop_hook(pointer), 0);
        }
    }

    #[test]
    fn mpmc_concurrent_producers_and_consumers_recycle_every_slot() {
        const JOBS: usize = 8192;
        let mut q = vec![0u64; 0x6008 / 8];
        let pointer = q.as_mut_ptr() as usize;
        let sequence =
            |number: usize| unsafe { &*((pointer + 8 + 4 * number) as *const AtomicU32) };
        for index in 0..2048 {
            sequence(index).store(index as u32, Ordering::Relaxed);
        }
        let following = AtomicU32::new(0);
        let visited = (0..JOBS)
            .map(|_| AtomicBool::new(false))
            .collect::<Vec<_>>();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..JOBS / 2 {
                        let position = following.fetch_add(1, Ordering::Relaxed);
                        let i = (position & MPMC_RING_MASK) as usize;
                        while sequence(i).load(Ordering::Acquire) != position {
                            assert!(std::time::Instant::now() < deadline);
                            std::thread::yield_now();
                        }
                        unsafe {
                            ((pointer + 0x2008 + i * 8) as *mut u64).write(position as u64 + 1)
                        };
                        sequence(i).store(position + 1, Ordering::Release);
                    }
                });
                scope.spawn(|| {
                    for _ in 0..JOBS / 2 {
                        loop {
                            let task = mpmc_pop_hook(pointer);
                            if task != 0 {
                                assert!(!visited[task as usize - 1].swap(true, Ordering::Relaxed));
                                break;
                            }
                            assert!(std::time::Instant::now() < deadline);
                            std::thread::yield_now();
                        }
                    }
                });
            }
        });
        assert!(
            visited
                .iter()
                .all(|this_visited| this_visited.load(Ordering::Relaxed))
        );
        assert_eq!(mpmc_pop_hook(pointer), 0);
    }

    #[test]
    fn mpmc_pop_hook_drains_and_returns_zero_when_empty() {
        #[repr(C)]
        struct MockQueue {
            enqueue_pos: AtomicU32,
            dequeue_pos: AtomicU32,
            seqs: [AtomicU32; 2048],
            items: [u64; 2048],
        }
        let mut q = Box::new(MockQueue {
            enqueue_pos: AtomicU32::new(1),
            dequeue_pos: AtomicU32::new(0),
            seqs: std::array::from_fn(|i| AtomicU32::new(i as u32)),
            items: [0u64; 2048],
        });
        q.items[0] = 0xDEAD_BEEF;
        q.seqs[0].store(1, Ordering::Release);
        let pointer = (&raw mut *q) as usize;
        assert_eq!(mpmc_pop_hook(pointer), 0xDEAD_BEEF);
        assert_eq!(q.seqs[0].load(Ordering::Acquire), MPMC_RING_STRIDE);
        assert_eq!(mpmc_pop_hook(pointer), 0);
    }
}

#[cfg(test)]
mod range_allocator_tests {
    use super::{RANGE_LOCK, RETAIL_BUILD, SLOT_ENSURE, slot_ensuring};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard};

    #[derive(Debug, PartialEq, Eq)]
    enum Step {
        Enter(usize),
        Original {
            owner: u64,
            size: u64,
            slot: u64,
            depth: i64,
        },
        Leave(usize),
    }

    static STEPS: Mutex<Vec<Step>> = Mutex::new(Vec::new());
    static DEPTH: AtomicI64 = AtomicI64::new(0);
    static SERIAL: Mutex<()> = Mutex::new(());

    fn steps() -> MutexGuard<'static, Vec<Step>> {
        STEPS.lock().unwrap_or_else(|error| error.into_inner())
    }

    extern "system" fn enter(lock: usize) {
        DEPTH.fetch_add(1, Ordering::SeqCst);
        steps().push(Step::Enter(lock));
    }

    extern "system" fn leave(lock: usize) {
        DEPTH.fetch_sub(1, Ordering::SeqCst);
        steps().push(Step::Leave(lock));
    }

    extern "system" fn original(holder: u64, size: u64, slot: u64) -> u64 {
        let depth = DEPTH.load(Ordering::SeqCst);
        steps().push(Step::Original {
            owner: holder,
            size,
            slot,
            depth,
        });
        holder.wrapping_mul(31) ^ size.rotate_left(7) ^ slot
    }

    fn slots() -> [&'static AtomicUsize; 4] {
        [&SLOT_ENSURE, &RANGE_LOCK[0], &RANGE_LOCK[1], &RANGE_LOCK[2]]
    }

    fn installed_now() -> [usize; 4] {
        slots().map(|slot| slot.load(Ordering::Acquire))
    }

    struct Installed {
        before: [usize; 4],
    }

    impl Installed {
        fn new(_serial: &MutexGuard<'static, ()>, values: [usize; 4]) -> Self {
            let earlier = installed_now();
            for (slot, value) in slots().into_iter().zip(values) {
                slot.store(value, Ordering::Release);
            }
            Self { before: earlier }
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            for (slot, value) in slots().into_iter().zip(self.before) {
                slot.store(value, Ordering::Release);
            }
        }
    }

    #[test]
    fn slot_ensure_runs_whole_inside_one_hold_of_the_range_lock() {
        let serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        let outside = installed_now();
        let unrelated = [0x1111_0000, 0x2222_0000, 0x3333_0000, 0x4444_0000];
        let around = Installed::new(&serial, unrelated);

        let lock_word = 0u64;
        let token = &raw const lock_word as usize;
        let mocks = Installed::new(
            &serial,
            [
                original as *const () as usize,
                enter as *const () as usize,
                leave as *const () as usize,
                token,
            ],
        );
        steps().clear();
        DEPTH.store(0, Ordering::SeqCst);

        let (holder, size, slot) = (0x1_2345_6789, 0x40_0000, 0x7FF6_A5C3_9E48);
        let result = slot_ensuring(holder, size, slot);
        drop(mocks);
        let after_mocks = installed_now();
        drop(around);

        assert_eq!(result, holder.wrapping_mul(31) ^ size.rotate_left(7) ^ slot);
        assert_eq!(
            *steps(),
            [
                Step::Enter(token),
                Step::Original {
                    owner: holder,
                    size,
                    slot,
                    depth: 1
                },
                Step::Leave(token),
            ]
        );
        assert_eq!(DEPTH.load(Ordering::SeqCst), 0);
        assert_eq!(after_mocks, unrelated);
        assert_eq!(installed_now(), outside);
    }

    struct Hold {
        step: usize,
        lock_lea: usize,
        before_lock: &'static [u8],
        lock_call: usize,
        unlock_lea: usize,
        before_unlock: &'static [u8],
        unlock_branch: usize,
        unlock_op: u8,
        end: usize,
    }

    const HOLDS: [Hold; 5] = [
        Hold {
            step: 0xBC_04D0,
            lock_lea: 0xBC_04D8,
            before_lock: &[],
            lock_call: 0xBC_04DF,
            unlock_lea: 0xBC_04FD,
            before_unlock: &[0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E],
            unlock_branch: 0xBC_050A,
            unlock_op: 0xE9,
            end: 0xBC_0529,
        },
        Hold {
            step: 0xBC_0530,
            lock_lea: 0xBC_0539,
            before_lock: &[0x89, 0xD6],
            lock_call: 0xBC_0542,
            unlock_lea: 0xBC_0596,
            before_unlock: &[0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E],
            unlock_branch: 0xBC_05A4,
            unlock_op: 0xE9,
            end: 0xBC_05A9,
        },
        Hold {
            step: 0xBC_05B0,
            lock_lea: 0xBC_05B8,
            before_lock: &[],
            lock_call: 0xBC_05BF,
            unlock_lea: 0xBC_05E8,
            before_unlock: &[0x48, 0x83, 0xC4, 0x28, 0x5F, 0x5E],
            unlock_branch: 0xBC_05F5,
            unlock_op: 0xE9,
            end: 0xBC_0635,
        },
        Hold {
            step: 0xBC_0670,
            lock_lea: 0xBC_067C,
            before_lock: &[0x44, 0x89, 0xCD, 0x44, 0x89, 0xC6, 0x89, 0xD7],
            lock_call: 0xBC_068B,
            unlock_lea: 0xBC_072C,
            before_unlock: &[0x48, 0x83, 0xC4, 0x30, 0x5B, 0x5D, 0x5F, 0x5E, 0x41, 0x5E],
            unlock_branch: 0xBC_073D,
            unlock_op: 0xE9,
            end: 0xBC_0742,
        },
        Hold {
            step: 0xBC_0750,
            lock_lea: 0xBC_0842,
            before_lock: &[0x88, 0x54, 0x24, 0x22, 0x44, 0x88, 0x44, 0x24, 0x23],
            lock_call: 0xBC_0852,
            unlock_lea: 0xBC_08DA,
            before_unlock: &[],
            unlock_branch: 0xBC_08E1,
            unlock_op: 0xE8,
            end: 0xBC_0A39,
        },
    ];

    const REACHED_FROM: [(usize, u8); 5] = [
        (0xBC_03A6, 0xE8),
        (0xBC_03B0, 0xE8),
        (0xBC_03D5, 0xE8),
        (0xBC_03F4, 0xE8),
        (0xBC_041E, 0xE9),
    ];

    #[test]
    #[ignore = "requires VELO_TEST_SCARLETT_EXE pointing to the retail Scarlett PE binary"]
    fn every_step_slot_ensure_locks_takes_the_same_lock_the_detour_holds() {
        let executable =
            std::env::var("VELO_TEST_SCARLETT_EXE").expect("set VELO_TEST_SCARLETT_EXE");
        let picture = std::fs::read(executable).expect("read the PE image");
        assert_eq!(blake3::hash(&picture).to_hex().as_str(), RETAIL_BUILD);
        let details = velo_pe::ImageInfo::parse(&picture).expect("parse the PE image");
        let raw_bytes = |image_offset: usize, length: usize| -> &[u8] {
            let location = details
                .rva_to_file_offset(u32::try_from(image_offset).unwrap())
                .unwrap_or_else(|| panic!("rva {image_offset:#x} outside the image"))
                as usize;
            &picture[location..location + length]
        };
        let rel32 = |image_offset: usize, length: usize| -> usize {
            let disp =
                i32::from_le_bytes(raw_bytes(image_offset + length - 4, 4).try_into().unwrap());
            (image_offset + length).wrapping_add_signed(disp as isize)
        };
        let branch = |image_offset: usize, operation: u8| -> usize {
            assert_eq!(
                raw_bytes(image_offset, 1),
                [operation],
                "title+{image_offset:#x} is not a {operation:#04x} rel32 branch"
            );
            rel32(image_offset, 5)
        };
        let lea_rcx = |image_offset: usize| -> usize {
            assert_eq!(
                raw_bytes(image_offset, 3),
                [0x48, 0x8D, 0x0D],
                "title+{image_offset:#x} is not lea rcx,[rip+d]"
            );
            rel32(image_offset, 7)
        };
        let functions: Vec<(usize, usize)> = {
            let exceptions =
                velo_pe::layout::data_directory_offset(&picture, 3).expect("exception directory");
            let field = |location: usize| {
                velo_pe::layout::read_u32(&picture, location).expect("exception directory entry")
                    as usize
            };
            raw_bytes(field(exceptions), field(exceptions + 4))
                .chunks_exact(12)
                .map(|record| {
                    let data_word = |location: usize| {
                        u32::from_le_bytes(record[location..location + 4].try_into().unwrap())
                            as usize
                    };
                    (data_word(0), data_word(4))
                })
                .collect()
        };
        let function_at = |image_offset: usize| {
            let mut holding = functions
                .iter()
                .copied()
                .filter(|&(begin, finish)| (begin..finish).contains(&image_offset));
            let first = holding.next();
            assert_eq!(
                holding.next(),
                None,
                "title+{image_offset:#x} lies in more than one function entry"
            );
            first
        };

        let hooks = velo_game::hooks::hooks(RETAIL_BUILD).expect("retail hooks");
        let this_range_allocator = hooks.range_allocator.expect("range allocator offsets");
        let this_slot_ensure = this_range_allocator.slot_ensure;
        assert_eq!(
            (this_slot_ensure.rva, this_slot_ensure.entry.len()),
            (0xBC_0380, 8)
        );
        assert_eq!(
            function_at(this_slot_ensure.rva),
            Some((0xBC_0380, 0xBC_0442))
        );
        assert_eq!(
            raw_bytes(this_slot_ensure.rva, this_slot_ensure.entry.len()),
            this_slot_ensure.entry
        );
        let lock = hooks.spin_fixes.expect("spin fix offsets").critical_lock;
        assert_eq!(this_range_allocator.lock_fn, lock.rva);
        assert_eq!(raw_bytes(lock.rva, lock.entry.len()), lock.entry);
        assert_eq!(
            raw_bytes(this_range_allocator.unlock_fn, 6),
            [0x48, 0x8B, 0x01, 0xFF, 0x49, 0x10]
        );

        for (hold, &(origin, operation)) in HOLDS.iter().zip(&REACHED_FROM) {
            let step = hold.step;
            assert_eq!(
                function_at(origin),
                function_at(this_slot_ensure.rva),
                "title+{origin:#x} is outside slot_ensure"
            );
            assert_eq!(
                branch(origin, operation),
                step,
                "slot_ensure does not reach title+{step:#x}"
            );
            assert_eq!(
                function_at(step),
                Some((step, hold.end)),
                "title+{step:#x} is not a function ending at {:#x}",
                hold.end
            );
            for site in [
                hold.lock_lea,
                hold.lock_call,
                hold.unlock_lea,
                hold.unlock_branch,
                hold.unlock_branch + 4,
            ] {
                assert_eq!(
                    function_at(site),
                    function_at(step),
                    "title+{step:#x} holds outside itself at {site:#x}"
                );
            }

            assert_eq!(
                lea_rcx(hold.lock_lea),
                this_range_allocator.lock,
                "title+{step:#x} locks another object"
            );
            assert_eq!(hold.lock_lea + 7 + hold.before_lock.len(), hold.lock_call);
            assert_eq!(
                raw_bytes(hold.lock_lea + 7, hold.before_lock.len()),
                hold.before_lock
            );
            assert_eq!(
                branch(hold.lock_call, 0xE8),
                this_range_allocator.lock_fn,
                "title+{step:#x} does not take the range lock"
            );

            assert!(hold.lock_call < hold.unlock_lea);
            assert_eq!(
                lea_rcx(hold.unlock_lea),
                this_range_allocator.lock,
                "title+{step:#x} unlocks another object"
            );
            assert_eq!(
                hold.unlock_lea + 7 + hold.before_unlock.len(),
                hold.unlock_branch
            );
            assert_eq!(
                raw_bytes(hold.unlock_lea + 7, hold.before_unlock.len()),
                hold.before_unlock
            );
            assert_eq!(
                branch(hold.unlock_branch, hold.unlock_op),
                this_range_allocator.unlock_fn,
                "title+{step:#x} does not release the range lock"
            );
        }
    }
}

#[cfg(test)]
mod sysdep_linked_recheck_tests {
    use super::{job_futex_enabled, sysdep_worker_wait};
    use crate::thread_policy::linked_recheck_enabled;
    use crate::thread_policy::sysdep_fake::{Pool, Worker};

    fn sleeper(linked: &Pool) -> (Pool, Worker) {
        assert!(
            job_futex_enabled() && linked_recheck_enabled(),
            "run with VELO_JOB_FUTEX and VELO_SYSDEP_LINKED_RECHECK unset or 1"
        );
        let local = Pool::new(1);
        local.link_to(Some(linked));
        let worker_thread = Worker::of(Some(&local));
        worker_thread.set_awake(0);
        (local, worker_thread)
    }

    #[test]
    fn a_worker_about_to_sleep_stays_awake_for_a_published_linked_job() {
        let linked = Pool::new(1);
        let (_local, worker_thread) = sleeper(&linked);
        linked.push(1, 0xABC);
        sysdep_worker_wait(worker_thread.at());
        assert_eq!(worker_thread.awake(), 1);
        assert_eq!(linked.pop(1), Some(0xABC));
    }

    #[test]
    fn a_worker_with_only_an_unpublished_linked_slot_goes_to_sleep() {
        let linked = Pool::new(1);
        let (_local, worker_thread) = sleeper(&linked);
        let _pos = linked.reserve(0);
        sysdep_worker_wait(worker_thread.at());
        assert_eq!(worker_thread.awake(), 0);
    }

    #[test]
    fn a_worker_whose_pool_is_unlinked_goes_to_sleep() {
        let linked = Pool::new(1);
        let (local, worker_thread) = sleeper(&linked);
        linked.push(0, 1);
        local.link_to(None);
        sysdep_worker_wait(worker_thread.at());
        assert_eq!(worker_thread.awake(), 0);
    }

    #[test]
    fn ttas_spin_cap_calibrates_intel_pause_and_honors_override() {
        use super::{
            CS_TTAS_SPIN_CAP_DEFAULT, CS_TTAS_SPIN_CAP_INTEL_DEFAULT, resolve_cs_ttas_spin_cap,
        };
        // AMD / non-hybrid pre-12th-gen Intel keeps 1024.
        assert_eq!(
            resolve_cs_ttas_spin_cap(None, false),
            (None, CS_TTAS_SPIN_CAP_DEFAULT)
        );
        assert_eq!(CS_TTAS_SPIN_CAP_DEFAULT, 1024);
        // Intel hybrid / 12th+ gen defaults to 512.
        assert_eq!(
            resolve_cs_ttas_spin_cap(None, true),
            (None, CS_TTAS_SPIN_CAP_INTEL_DEFAULT)
        );
        assert_eq!(CS_TTAS_SPIN_CAP_INTEL_DEFAULT, 512);
        // Explicit VELO_TTAS_SPIN_CAP overrides both.
        assert_eq!(
            resolve_cs_ttas_spin_cap(Some("1024"), true),
            (Some(1024), 512)
        );
        assert_eq!(
            resolve_cs_ttas_spin_cap(Some(" 256 "), false),
            (Some(256), 1024)
        );
        assert_eq!(resolve_cs_ttas_spin_cap(Some("0"), true), (Some(0), 512));
        // Out-of-range or invalid values fall back to the CPU default.
        assert_eq!(resolve_cs_ttas_spin_cap(Some("20000"), true), (None, 512));
        assert_eq!(resolve_cs_ttas_spin_cap(Some("bad"), false), (None, 1024));
    }
}

#[cfg(test)]
mod frame_ring_tests {
    use super::{
        FRAME_RING_MAX_PAGES, FRAME_RING_MAX_POOL_BYTES, FRAME_RING_MIN_PAGES,
        frame_ring_site_matches, parse_frame_ring_config, resolve_frame_ring_values,
    };

    #[test]
    fn env_parsing_defaults_off_and_clamps_to_safe_bounds() {
        // Unset or zero disables the hook completely.
        assert_eq!(parse_frame_ring_config(None, None), (None, vec![]));
        assert_eq!(
            parse_frame_ring_config(Some("0"), Some("0")),
            (None, vec![])
        );
        assert_eq!(
            parse_frame_ring_config(Some("off"), Some("false")),
            (None, vec![])
        );
        assert_eq!(parse_frame_ring_config(Some(" "), Some("")), (None, vec![]));

        // Valid pages in range.
        let (config, warns) = parse_frame_ring_config(Some("255"), None);
        assert!(warns.is_empty());
        let config = config.expect("active");
        assert_eq!(config.pages, Some(255));
        assert_eq!(config.pages_clamped_from, None);
        assert_eq!(config.page_bytes, None);

        // Pages above 255 clamp to the 8-bit packed quota ceiling (255).
        let (config, warns) = parse_frame_ring_config(Some("512"), None);
        assert!(warns.is_empty());
        let config = config.expect("active");
        assert_eq!(config.pages, Some(FRAME_RING_MAX_PAGES));
        assert_eq!(config.pages_clamped_from, Some(512));

        // Pages below 32 clamp up to 32.
        let (config, warns) = parse_frame_ring_config(Some("8"), None);
        assert!(warns.is_empty());
        let config = config.expect("active");
        assert_eq!(config.pages, Some(FRAME_RING_MIN_PAGES));
        assert_eq!(config.pages_clamped_from, Some(8));

        // Page size rounds up to 64 KiB and clamps to 64..=4096 KiB.
        let (config, warns) = parse_frame_ring_config(None, Some("200"));
        assert!(warns.is_empty());
        let config = config.expect("active");
        assert_eq!(config.page_bytes, Some(256 * 1024));
        assert_eq!(config.page_kb_adjusted_from, Some(200));

        let (config, warns) = parse_frame_ring_config(None, Some("8192"));
        assert!(warns.is_empty());
        let config = config.expect("active");
        assert_eq!(config.page_bytes, Some(4096 * 1024));
        assert_eq!(config.page_kb_adjusted_from, Some(8192));

        // Invalid values warn without enabling an override.
        let (config, warns) = parse_frame_ring_config(Some("bogus"), Some("nope"));
        assert!(config.is_none());
        assert_eq!(warns.len(), 2);
    }

    #[test]
    fn resolve_preserves_stock_and_enforces_256_mib_pool_budget() {
        // Stock title values: 216 pages x 128 KiB = 27 MiB.
        let (config, _) = parse_frame_ring_config(None, Some("512"));
        let (pages, raw_bytes, capped) =
            resolve_frame_ring_values(216, 128 * 1024, config.unwrap());
        assert_eq!(pages, 216);
        assert_eq!(raw_bytes, 512 * 1024);
        assert!(!capped);
        assert_eq!(u64::from(pages) * u64::from(raw_bytes), 108 * 1024 * 1024);

        // 255 pages x 1024 KiB = 255 MiB fits cleanly under 256 MiB.
        let (config, _) = parse_frame_ring_config(Some("255"), Some("1024"));
        let (pages, raw_bytes, capped) =
            resolve_frame_ring_values(216, 128 * 1024, config.unwrap());
        assert_eq!(pages, 255);
        assert_eq!(raw_bytes, 1024 * 1024);
        assert!(!capped);
        assert!(u64::from(pages) * u64::from(raw_bytes) <= FRAME_RING_MAX_POOL_BYTES);

        // 216 pages x 2048 KiB (432 MiB) caps page size down to 64 KiB multiple <= 256 MiB.
        let (config, _) = parse_frame_ring_config(None, Some("2048"));
        let (pages, raw_bytes, capped) =
            resolve_frame_ring_values(216, 128 * 1024, config.unwrap());
        assert_eq!(pages, 216);
        assert!(capped);
        assert_eq!(raw_bytes % (64 * 1024), 0);
        assert!(u64::from(pages) * u64::from(raw_bytes) <= FRAME_RING_MAX_POOL_BYTES);
        assert!(u64::from(pages) * u64::from(raw_bytes) < u64::from(u32::MAX));

        // 64 pages x 4096 KiB = 256 MiB exact fit.
        let (config, _) = parse_frame_ring_config(Some("64"), Some("4096"));
        let (pages, raw_bytes, capped) =
            resolve_frame_ring_values(216, 128 * 1024, config.unwrap());
        assert_eq!(pages, 64);
        assert_eq!(raw_bytes, 4096 * 1024);
        assert!(!capped);
        assert_eq!(
            u64::from(pages) * u64::from(raw_bytes),
            FRAME_RING_MAX_POOL_BYTES
        );

        // Zero stock fields use the title's FUN_145c5ff00 fallbacks (32 pages, 256 KiB).
        let (config, _) = parse_frame_ring_config(Some("128"), None);
        let (pages, raw_bytes, capped) = resolve_frame_ring_values(0, 0, config.unwrap());
        assert_eq!(pages, 128);
        assert_eq!(raw_bytes, 256 * 1024);
        assert!(!capped);
    }

    #[test]
    fn hook_site_validation_matches_retail_bytes_and_rejects_mismatches() {
        let fr = velo_game::hooks::hooks(
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        )
        .and_then(|value| value.frame_ring)
        .expect("1.0.2.1 frame_ring table");

        // Exact retail bytes from FUN_142478440 + 0x2478465 pass.
        let good_prologue = [
            0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
        ];
        let good_anchor = [
            0xE8, 0xF6, 0x35, 0x83, 0x03, 0x8B, 0x05, 0xA0, 0xB4, 0x4C, 0x08,
        ];
        assert!(frame_ring_site_matches(&fr, &good_prologue, &good_anchor));

        // Corrupted prologue fails.
        let mut bad_prologue = good_prologue;
        bad_prologue[0] = 0x90;
        assert!(!frame_ring_site_matches(&fr, &bad_prologue, &good_anchor));

        // Corrupted RIP-relative displacement in anchor fails.
        let mut bad_anchor = good_anchor;
        bad_anchor[7] ^= 0x01;
        assert!(!frame_ring_site_matches(&fr, &good_prologue, &bad_anchor));
    }

    #[test]
    fn aim_vignette_env_parsing_respects_explicit_override_and_vignette_fallback() {
        use crate::hooks::aim_vignette_enabled;
        // Default on when both unset/empty.
        assert!(aim_vignette_enabled(None, None));
        assert!(aim_vignette_enabled(Some(""), Some("")));
        assert!(aim_vignette_enabled(Some("1"), None));
        assert!(aim_vignette_enabled(Some("on"), None));
        assert!(aim_vignette_enabled(Some("true"), None));

        // Explicit VELO_AIM_VIGNETTE=0 disables regardless of VELO_VIGNETTE.
        for off in ["0", "off", "OFF", "false", "no", " 0 "] {
            assert!(!aim_vignette_enabled(Some(off), None), "aim={off}");
            assert!(
                !aim_vignette_enabled(Some(off), Some("1")),
                "aim={off}, vig=1"
            );
        }

        // VELO_VIGNETTE=0 disables AimVignette when VELO_AIM_VIGNETTE is unset/empty.
        for off in ["0", "off", "false", "no"] {
            assert!(!aim_vignette_enabled(None, Some(off)), "vig={off}");
            assert!(
                !aim_vignette_enabled(Some(""), Some(off)),
                "aim='', vig={off}"
            );
        }

        // Explicit VELO_AIM_VIGNETTE=1 overrides VELO_VIGNETTE=0.
        assert!(aim_vignette_enabled(Some("1"), Some("0")));
        assert!(aim_vignette_enabled(Some("on"), Some("off")));
        assert!(aim_vignette_enabled(Some("true"), Some("false")));
    }

    #[test]
    fn aim_vignette_patches_validate_both_guards_and_roll_back_atomically() {
        use crate::hooks::apply_aim_vignette_patches;
        let p = *velo_game::hooks::hooks(
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        )
        .and_then(|value| value.aim_vignette.as_ref())
        .expect("1.0.2.1 aim_vignette table");
        let [
            (aim_image_offset, aim_guard),
            (fast_image_offset, fast_guard),
        ] = p.guards;
        let [aim_jmp, fast_jmp] = p.jumps();
        let base = 0x1000_0000usize;
        let span = (fast_image_offset + fast_guard.len()) - aim_image_offset;
        let make_memory = || {
            let mut m = vec![0x90u8; span];
            m[..aim_guard.len()].copy_from_slice(aim_guard);
            m[fast_image_offset - aim_image_offset
                ..fast_image_offset - aim_image_offset + fast_guard.len()]
                .copy_from_slice(fast_guard);
            m
        };

        // 1. Mismatched second guard aborts before patching first site.
        let mut bad = make_memory();
        bad[fast_image_offset - aim_image_offset] ^= 0xFF;
        let mut writes = 0usize;
        let resource = apply_aim_vignette_patches(
            &p,
            base,
            |address, length| {
                bad[address - (base + aim_image_offset)
                    ..address - (base + aim_image_offset) + length]
                    .to_vec()
            },
            |_, _, _| {
                writes += 1;
                Ok(())
            },
        );
        assert!(resource.is_err());
        assert_eq!(writes, 0);

        // 2. Matching guards patch both jne -> jmp cleanly.
        let memory = std::cell::RefCell::new(make_memory());
        let succeeded = apply_aim_vignette_patches(
            &p,
            base,
            |address, length| {
                let this_memory = memory.borrow();
                this_memory[address - (base + aim_image_offset)
                    ..address - (base + aim_image_offset) + length]
                    .to_vec()
            },
            |address, previous, updated| {
                let mut this_memory = memory.borrow_mut();
                let off = address - (base + aim_image_offset);
                assert_eq!(&this_memory[off..off + previous.len()], previous);
                this_memory[off..off + updated.len()].copy_from_slice(updated);
                Ok(())
            },
        );
        assert_eq!(succeeded, Ok([aim_jmp, fast_jmp]));
        let memory = memory.into_inner();
        assert_eq!(
            &memory[aim_jmp - aim_image_offset..aim_jmp - aim_image_offset + 2],
            &[0xEB, 0x27]
        );
        assert_eq!(
            &memory[fast_jmp - aim_image_offset..fast_jmp - aim_image_offset + 2],
            &[0xEB, 0x43]
        );

        // 3. Failure on second patch rolls back the first patch verbatim.
        let initial = make_memory();
        let memory = std::cell::RefCell::new(initial.clone());
        let mut call = 0usize;
        let error = apply_aim_vignette_patches(
            &p,
            base,
            |address, length| {
                let this_memory = memory.borrow();
                this_memory[address - (base + aim_image_offset)
                    ..address - (base + aim_image_offset) + length]
                    .to_vec()
            },
            |address, previous, updated| {
                call += 1;
                if call == 2 {
                    return Err("simulated second patch failure".into());
                }
                let mut this_memory = memory.borrow_mut();
                let off = address - (base + aim_image_offset);
                assert_eq!(&this_memory[off..off + previous.len()], previous);
                this_memory[off..off + updated.len()].copy_from_slice(updated);
                Ok(())
            },
        );
        assert!(error.is_err());
        assert_eq!(
            call, 3,
            "first patch + failed second patch + rollback of first patch"
        );
        assert_eq!(
            memory.into_inner(),
            initial,
            "first patch must be restored verbatim on rollback"
        );
    }
}

#[cfg(test)]
mod dyn_compaction_tests {
    use super::{parse_opt_in, place_dyn_compaction};
    use velo_game::hooks;
    use velo_game::hooks::Load;

    const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    fn descriptor() -> Load {
        hooks::hooks(RETAIL_BUILD)
            .and_then(|value| value.dyn_compaction)
            .expect("1.0.2.1 dyn_compaction entry")
    }

    #[test]
    fn tlas_audit_decodes_the_titles_create_word() {
        let lists = [0x1000u64, 0x2000, 0x3000];
        let data_word = (2 << 26) | 0x1000_0000 | 4867;
        let create = super::tlas_create(data_word, 1 << 1, 0x2000, 3, |i| lists[i as usize]);
        assert_eq!(
            create,
            super::TlasCreate {
                scene: Some(1),
                partition: Some(1),
                instances: 4867,
                flags: 0b0110
            }
        );
        let unknown = super::tlas_create(0xC000_0001, 0, 0x4000, 3, |i| lists[i as usize]);
        assert_eq!(
            unknown,
            super::TlasCreate {
                scene: None,
                partition: None,
                instances: 1,
                flags: 0b11_0000
            }
        );
        let capped = super::tlas_create(1, 1, 0x9999, u32::MAX, |i| u64::from(i) + 0x9999 - 64);
        assert_eq!(
            capped.scene, None,
            "the scene search stops at the audit's bound"
        );
    }

    #[test]
    fn opt_in_levers_are_off_unless_asked() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("no")] {
            assert!(!parse_opt_in(off), "{off:?}");
        }
        for enabled in [Some("1"), Some(" 1 "), Some("true"), Some("ON")] {
            assert!(parse_opt_in(enabled), "{enabled:?}");
        }
    }

    #[test]
    fn dyn_compaction_gut_patches_the_retail_bytes() {
        let descriptor_result = descriptor();
        let mut code = descriptor_result.old.to_vec().into_boxed_slice();
        let base = (code.as_mut_ptr() as usize).wrapping_sub(descriptor_result.rva);
        unsafe { place_dyn_compaction(descriptor_result, base) }
            .expect("the retail bytes are patched");
        assert_eq!(&code[..], descriptor_result.new);
    }

    #[test]
    fn dyn_compaction_gut_fails_closed_on_any_other_byte() {
        let descriptor_result = descriptor();
        for location in [0, 8, 13, 18, descriptor_result.old.len() - 1] {
            let mut code = descriptor_result.old.to_vec().into_boxed_slice();
            code[location] ^= 0x01;
            let earlier = code.clone();
            let base = (code.as_mut_ptr() as usize).wrapping_sub(descriptor_result.rva);
            let placed = unsafe { place_dyn_compaction(descriptor_result, base) };
            assert!(
                matches!(placed, Err(velo_loader::DetourError::OtherCode(_))),
                "byte {location}: {placed:?}"
            );
            assert_eq!(
                code, earlier,
                "byte {location}: a mismatched window is left as it was"
            );
        }
    }
}

struct TitleEdit {
    rva: usize,
    old: &'static [u8],
    new: &'static [u8],
}

const ULTRA_PLUS_POOL: &[TitleEdit] = &[TitleEdit {
    rva: 0x0325_e744,
    old: &[0x83, 0xf9, 0x03, 0x74, 0x3e],
    new: &[0x83, 0xf9, 0x03, 0x7d, 0x3e],
}];

unsafe fn title_edits(base: usize, what: &str, edits: &[TitleEdit]) -> bool {
    let has = |image_offset: usize, raw_bytes: &[u8]| unsafe {
        slice::from_raw_parts((base + image_offset) as *const u8, raw_bytes.len()) == raw_bytes
    };
    if !edits.iter().all(|edit| has(edit.rva, edit.old)) {
        tracing::warn!(
            "hook: structure quality 4 keeps {what}: the title's code there is not as this build ships it"
        );
        return false;
    }
    for e in edits {
        if let Err(err) = unsafe { velo_loader::patch(base + e.rva, e.old, e.new) } {
            tracing::warn!(
                "hook: structure quality 4 keeps {what}: title+{:#x} not patched: {err}",
                e.rva
            );
            return false;
        }
    }
    true
}

pub fn ultra_plus_structures(blake3_hex: &str, base: usize) {
    if blake3_hex != RETAIL_BUILD {
        tracing::debug!("hook: none for this build (structure quality 4's pool)");
        return;
    }
    if unsafe {
        title_edits(
            base,
            "its own structure pool (384 entries, 500 MiB)",
            ULTRA_PLUS_POOL,
        )
    } {
        tracing::info!(
            "hook: structure quality 4 gets level 3's structure pool (1,024 entries and 700 MiB for 384 and 500)"
        );
    }
}

#[cfg(test)]
mod ultra_plus_tests {
    use super::{ULTRA_PLUS_POOL, title_edits};

    #[test]
    fn the_pool_edit_sends_level_3_and_above_where_level_3_went() {
        let [e] = ULTRA_PLUS_POOL else {
            panic!("one edit")
        };
        assert_eq!(e.old, &[0x83, 0xf9, 0x03, 0x74, 0x3e][..]);
        let differing: Vec<usize> = (0..e.old.len())
            .filter(|&index| e.old[index] != e.new[index])
            .collect();
        assert_eq!(e.old.len(), e.new.len());
        assert_eq!(differing, vec![3]);
        assert_eq!(e.new[3], 0x7d);
        assert_eq!(e.rva, 0x0325_e740 + 4);
        assert_eq!(e.rva + e.new.len() + usize::from(e.new[4]), 0x0325_e787);
    }

    #[test]
    fn a_title_whose_code_differs_is_left_untouched() {
        let [e] = ULTRA_PLUS_POOL else {
            panic!("one edit")
        };
        let mut picture = vec![0x90u8; e.rva + 16];
        let earlier = picture.clone();
        assert!(!unsafe { title_edits(picture.as_mut_ptr() as usize, "test", ULTRA_PLUS_POOL) });
        assert_eq!(picture, earlier);
    }
}
