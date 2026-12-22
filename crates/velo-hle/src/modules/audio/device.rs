//! `VELO_AUDIO_DEVICE_MS=<ms>` (at most 200; off unless set): a shared-mode
//! WASAPI stream the title asks with a shorter buffer is asked this long, so
//! a frame that runs late leaves more queued sound before the device runs
//! dry (a crackle). Adds up to `(this - title_buffer)` ms of latency when
//! the title keeps its buffer full (GPL-3.0-or-later)
//! (`IAudioClient::Initialize` hook only).
//!
//! Observe the host interfaces discovered from the default render endpoint.

use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::Builder;
use windows::Win32::Foundation::E_FAIL;

#[path = "spatial.rs"]
mod spatial;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}

const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid {
    d1: 0xBCDE_0395,
    d2: 0xE52F,
    d3: 0x467C,
    d4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};
const IID_MM_DEVICE_ENUMERATOR: Guid = Guid {
    d1: 0xA956_64D2,
    d2: 0x9614,
    d3: 0x4F35,
    d4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};
const IID_AUDIO_CLIENT: Guid = Guid {
    d1: 0x1CB9_AD4C,
    d2: 0xDBFA,
    d3: 0x4C32,
    d4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};

type Obj = *mut c_void;
type ReleaseFn = unsafe extern "system" fn(Obj) -> u32;
type GetDefaultFn = unsafe extern "system" fn(Obj, u32, u32, *mut Obj) -> i32;
type ActivateFn = unsafe extern "system" fn(Obj, *const Guid, u32, *const c_void, *mut Obj) -> i32;
type InitFn = unsafe extern "system" fn(Obj, u32, u32, i64, i64, *const c_void, *const Guid) -> i32;

// Method table slots (IUnknown 0-2, then the interface's methods in order).
const RELEASE: usize = 2;
const INITIALIZE: usize = 3;

/// Maximum shared-mode WASAPI buffer floor (`VELO_AUDIO_DEVICE_MS`).
const MAX_DEVICE_MS: i64 = 200;
/// 100 ns REFERENCE_TIME units per millisecond.
const HNS_PER_MS: i64 = 10_000;

static AUDIO_CLIENT: Hook = Hook::new();

/// Parses `VELO_AUDIO_DEVICE_MS` into milliseconds in `0..=200` (`0`: off).
/// Accepts numeric values (`40`, `80`, `120`, ...) as well as launcher presets
/// (`default`/`off` => 0, `low` => 40, `medium` => 80, `high` => 120).
fn parse_device_ms(value: Option<&str>) -> i64 {
    let Some(raw_value) = value.map(str::trim).filter(|item| !item.is_empty()) else {
        return 0;
    };
    if raw_value.eq_ignore_ascii_case("default") || raw_value.eq_ignore_ascii_case("off") {
        return 0;
    }
    if raw_value.eq_ignore_ascii_case("low") {
        return 40;
    }
    if raw_value.eq_ignore_ascii_case("medium") {
        return 80;
    }
    if raw_value.eq_ignore_ascii_case("high") {
        return 120;
    }
    raw_value
        .parse::<i64>()
        .unwrap_or(0)
        .clamp(0, MAX_DEVICE_MS)
}

/// `VELO_AUDIO_DEVICE_MS`, in 100 ns units (`0`: off).
fn raise_to() -> i64 {
    static AT: OnceLock<i64> = OnceLock::new();
    *AT.get_or_init(|| {
        parse_device_ms(env::var("VELO_AUDIO_DEVICE_MS").ok().as_deref()) * HNS_PER_MS
    })
}

/// The buffer duration to ask: `raise` for a shared-mode stream (`mode == 0`)
/// asked shorter, else the title's own duration.
fn asked(chosen_mode: u32, duration: i64, raise: i64) -> i64 {
    if chosen_mode == 0 && raise > duration {
        raise
    } else {
        duration
    }
}

unsafe extern "system" fn h_initialize(
    object: Obj,
    chosen_mode: u32,
    flag_bits: u32,
    duration: i64,
    period: i64,
    format: *const c_void,
    session: *const Guid,
) -> i32 {
    // SAFETY: this hook is installed on live IAudioClient objects.
    let Some(address) = AUDIO_CLIENT.original(unsafe { table(object) }) else {
        return E_FAIL.0;
    };
    // SAFETY: the recorded method is an IAudioClient::Initialize pointer.
    let transmute_result = unsafe { mem::transmute::<usize, InitFn>(address) };
    let target = asked(chosen_mode, duration, raise_to());
    // SAFETY: the title's arguments, with only the shared-mode buffer duration raised.
    let mut hr = unsafe {
        transmute_result(
            object,
            chosen_mode,
            flag_bits,
            target,
            period,
            format,
            session,
        )
    };
    let refused = hr < 0 && target != duration;
    if refused {
        // SAFETY: fallback to the exact arguments asked by the title.
        hr = unsafe {
            transmute_result(
                object,
                chosen_mode,
                flag_bits,
                duration,
                period,
                format,
                session,
            )
        };
    }
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::info!(
            hr = format_args!("{hr:#x}"),
            title_ms = duration as f64 / 1e4,
            asked_ms = target as f64 / 1e4,
            refused,
            "audio WASAPI stream initialized"
        );
    }
    hr
}

/// Original methods are published before the slot changes; only
/// installation locks. A different implementation keeps its own original.
struct Hook([OnceLock<(usize, usize)>; 4]);

impl Hook {
    const fn new() -> Self {
        Self([const { OnceLock::new() }; 4])
    }

    fn original(&self, table: *mut usize) -> Option<usize> {
        let mut originals = self.0.iter().filter_map(OnceLock::get);
        if let Some(&(_, initial)) = originals
            .clone()
            .find(|(lookup_key, _)| *lookup_key == table as usize)
        {
            return Some(initial);
        }
        // A copied table retains the hook. Forward only when the original is unambiguous.
        let &(_, initial) = originals.next()?;
        originals
            .all(|&(_, another)| another == initial)
            .then_some(initial)
    }

    fn install(&self, table: *mut usize, slot: usize, ours: usize) -> bool {
        use windows_sys::Win32::System::Memory::{
            PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect,
        };
        static PATCH: Mutex<()> = Mutex::new(());
        let _guard = PATCH.lock().unwrap_or_else(|error| error.into_inner());
        if self
            .0
            .iter()
            .filter_map(OnceLock::get)
            .any(|(lookup_key, _)| *lookup_key == table as usize)
        {
            return true;
        }
        // SAFETY: callers supply a live, aligned COM vtable. PATCH serializes our writes.
        let (entry, initial) = unsafe {
            let entry = table.add(slot);
            (entry, entry.read())
        };
        if initial == ours {
            return self.original(table).is_some();
        }
        let Some(record) = self.0.iter().find(|record| record.get().is_none()) else {
            return false;
        };
        if !pin(table as usize) {
            return false;
        }
        // SAFETY: known COM slot in a pinned table. This pointer-sized slot
        // is naturally aligned and made writable before the swap.
        unsafe {
            let mut flag_bits: PAGE_PROTECTION_FLAGS = 0;
            if VirtualProtect(
                entry.cast(),
                size_of::<usize>(),
                PAGE_READWRITE,
                &mut flag_bits,
            ) == 0
            {
                return false;
            }
            let _ = record.set((table as usize, initial));
            AtomicUsize::from_ptr(entry).store(ours, Ordering::Release);
            let mut back: PAGE_PROTECTION_FLAGS = 0;
            VirtualProtect(entry.cast(), size_of::<usize>(), flag_bits, &mut back);
        }
        true
    }
}

unsafe fn table(object: Obj) -> *mut usize {
    // SAFETY: a live COM object has a vtable pointer in its first word.
    unsafe { object.cast::<*mut usize>().read() }
}

unsafe fn release(object: Obj) {
    if !object.is_null() {
        // SAFETY: this COM object has IUnknown::Release in slot 2.
        unsafe { mem::transmute::<usize, ReleaseFn>(*table(object).add(RELEASE))(object) };
    }
}

/// Keeps the module holding `address` loaded for the rest of the run.
fn pin(address: usize) -> bool {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };
    let mut module = ptr::null_mut();
    // SAFETY: an address inside a loaded module.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            address as *const u16,
            &mut module,
        ) != 0
    }
}

fn ole(name: &[u8]) -> usize {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let library: Vec<u16> = "ole32.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a system DLL loaded from System32; NUL-terminated names.
    unsafe {
        let module = LoadLibraryExW(
            library.as_ptr(),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return 0;
        }
        GetProcAddress(module, name.as_ptr()).map_or(0, |value| value as usize)
    }
}

/// Discover vtables in a separate COM apartment, once.
pub(super) fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let spawned = Builder::new()
            .name("velo audio device hook".into())
            .spawn(|| match probe() {
                Ok(()) => tracing::info!(
                    buffer_floor_ms = raise_to() / HNS_PER_MS,
                    "audio device diagnostics ready"
                ),
                Err(why) => tracing::info!(%why, "audio device diagnostics unavailable"),
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "audio device diagnostics thread unavailable");
        }
    });
}

/// Makes a client of our own to find the class's method table, then hooks it.
fn probe() -> Result<(), String> {
    type CoInit = unsafe extern "system" fn(*const c_void, u32) -> i32;
    type CoCreate = unsafe extern "system" fn(*const Guid, Obj, u32, *const Guid, *mut Obj) -> i32;
    type CoUninit = unsafe extern "system" fn();
    const CLSCTX_ALL: u32 = 0x17;
    let (initial, create, uninit) = (
        ole(b"CoInitializeEx\0"),
        ole(b"CoCreateInstance\0"),
        ole(b"CoUninitialize\0"),
    );
    if initial == 0 || create == 0 || uninit == 0 {
        return Err("ole32's COM entry points not found".into());
    }
    // SAFETY: the exports have these signatures; every successful COM
    // creation is released before this apartment is uninitialized.
    unsafe {
        let initial: CoInit = mem::transmute(initial);
        let create: CoCreate = mem::transmute(create);
        let uninit: CoUninit = mem::transmute(uninit);
        let com = initial(ptr::null(), 0);
        if com < 0 {
            return Err(format!("COM initialization failed ({com:#x})"));
        }
        let mut enumerator: Obj = ptr::null_mut();
        let mut device: Obj = ptr::null_mut();
        let mut client: Obj = ptr::null_mut();
        let result = (|| {
            let status_code = create(
                &CLSID_MM_DEVICE_ENUMERATOR,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_MM_DEVICE_ENUMERATOR,
                &mut enumerator,
            );
            if status_code < 0 {
                return Err(format!("no device enumerator ({status_code:#x})"));
            }
            let status_code = mem::transmute::<usize, GetDefaultFn>(*table(enumerator).add(4))(
                enumerator,
                0,
                0,
                &mut device,
            );
            if status_code < 0 {
                return Err(format!("no default render device ({status_code:#x})"));
            }
            let activate = mem::transmute::<usize, ActivateFn>(*table(device).add(3));
            let spatial = spatial::install(device);
            let status_code = activate(
                device,
                &IID_AUDIO_CLIENT,
                CLSCTX_ALL,
                ptr::null(),
                &mut client,
            );
            let wasapi = status_code >= 0
                && !client.is_null()
                && AUDIO_CLIENT.install(table(client), INITIALIZE, h_initialize as InitFn as usize);
            if spatial || wasapi {
                tracing::info!(spatial, wasapi, "audio endpoint hooks");
                Ok(())
            } else {
                Err(format!(
                    "endpoint hooks unavailable (WASAPI {status_code:#x})"
                ))
            }
        })();
        release(client);
        release(device);
        release(enumerator);
        uninit();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrecorded_com_vtable_requires_an_unambiguous_original() {
        let hook = Hook::new();
        let unknown = std::ptr::without_provenance_mut(3);
        assert_eq!(hook.original(unknown), None);
        assert_eq!(hook.0[0].set((1, 10)), Ok(()));
        assert_eq!(hook.original(unknown), Some(10));
        assert_eq!(hook.0[1].set((2, 20)), Ok(()));
        assert_eq!(hook.original(unknown), None);
        assert_eq!(hook.original(std::ptr::without_provenance_mut(1)), Some(10));
        assert_eq!(hook.original(std::ptr::without_provenance_mut(2)), Some(20));
    }

    #[test]
    fn installing_an_already_hooked_copy_never_records_the_hook_as_an_original() {
        let hook = Hook::new();
        let ours = 20;
        let mut duplicate = [ours];
        assert_eq!(hook.0[0].set((1, 10)), Ok(()));
        assert!(hook.install(duplicate.as_mut_ptr(), 0, ours));
        assert!(hook.0[1].get().is_none());
        assert_eq!(hook.original(duplicate.as_mut_ptr()), Some(10));
    }

    #[test]
    fn device_ms_parses_numeric_aliases_and_clamps() {
        assert_eq!(parse_device_ms(None), 0);
        assert_eq!(parse_device_ms(Some("")), 0);
        assert_eq!(parse_device_ms(Some("default")), 0);
        assert_eq!(parse_device_ms(Some("OFF")), 0);
        assert_eq!(parse_device_ms(Some("0")), 0);
        assert_eq!(parse_device_ms(Some("-25")), 0);
        assert_eq!(parse_device_ms(Some(" 40 ")), 40);
        assert_eq!(parse_device_ms(Some("80")), 80);
        assert_eq!(parse_device_ms(Some("120")), 120);
        assert_eq!(parse_device_ms(Some("low")), 40);
        assert_eq!(parse_device_ms(Some("medium")), 80);
        assert_eq!(parse_device_ms(Some("HIGH")), 120);
        assert_eq!(parse_device_ms(Some("500")), MAX_DEVICE_MS);
        assert_eq!(parse_device_ms(Some("bogus")), 0);
    }

    #[test]
    fn only_a_shorter_shared_buffer_is_raised() {
        assert_eq!(
            asked(0, 20 * HNS_PER_MS, 100 * HNS_PER_MS),
            100 * HNS_PER_MS
        );
        assert_eq!(
            asked(0, 150 * HNS_PER_MS, 100 * HNS_PER_MS),
            150 * HNS_PER_MS
        );
        // Exclusive mode, or the switch off: leave as asked.
        assert_eq!(asked(1, 20 * HNS_PER_MS, 100 * HNS_PER_MS), 20 * HNS_PER_MS);
        assert_eq!(asked(0, 20 * HNS_PER_MS, 0), 20 * HNS_PER_MS);
    }
}
