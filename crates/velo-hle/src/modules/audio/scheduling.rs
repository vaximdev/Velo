//! Mixer scheduling is chosen when the title sets its priority, then
//! applied to the running mixer at its first XMA read. MMCSS is thread-local.

use std::cell::{Cell, RefCell};
use std::env;
use std::mem;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleA, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, GetThreadId, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_TIME_CRITICAL,
};

use super::telemetry;

pub(in crate::modules) const TITLE_MIX_WORKER: usize = 0x221_c1f0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::modules) struct MixerPolicy {
    pub(in crate::modules) priority: i32,
    mmcss: bool,
}

pub(super) fn mixer_policy(
    image_offset: usize,
    requested: i32,
    priority: Option<&str>,
    demote: Option<&str>,
) -> Option<MixerPolicy> {
    if image_offset != TITLE_MIX_WORKER || requested != THREAD_PRIORITY_TIME_CRITICAL {
        return None;
    }
    let explicit = priority.and_then(|this_priority| this_priority.trim().parse().ok());
    let demote = demote.is_some_and(|this_demote| this_demote.trim() == "1");
    Some(MixerPolicy {
        priority: explicit.unwrap_or(if demote {
            THREAD_PRIORITY_ABOVE_NORMAL
        } else {
            requested
        }),
        mmcss: !demote && explicit.is_none(),
    })
}

pub(in crate::modules) fn title_policy(image_offset: usize, requested: i32) -> Option<MixerPolicy> {
    if image_offset != TITLE_MIX_WORKER || requested != THREAD_PRIORITY_TIME_CRITICAL {
        return None;
    }
    let priority = env::var("VELO_AUDIO_PRIO").ok();
    let demote = env::var("VELO_AUDIO_MIXER_DEMOTE").ok();
    mixer_policy(
        image_offset,
        requested,
        priority.as_deref(),
        demote.as_deref(),
    )
}

type Join = unsafe extern "system" fn(*const u16, *mut u32) -> HANDLE;
type Revert = unsafe extern "system" fn(HANDLE) -> i32;

pub(super) struct AudioClass {
    handle: HANDLE,
    revert: Revert,
}

impl AudioClass {
    pub(super) fn pro_audio() -> Option<Self> {
        static EXPORTS: OnceLock<Option<(Join, Revert)>> = OnceLock::new();
        let &(join, revert) = EXPORTS
            .get_or_init(|| {
                // SAFETY: all DLL and export names are NUL-terminated. The avrt
                // reference is retained for the process lifetime.
                unsafe {
                    let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
                    if !ntdll.is_null()
                        && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
                    {
                        return None;
                    }
                    let name: Vec<_> = "avrt.dll".encode_utf16().chain([0]).collect();
                    let library = LoadLibraryExW(
                        name.as_ptr(),
                        ptr::null_mut(),
                        LOAD_LIBRARY_SEARCH_SYSTEM32,
                    );
                    if library.is_null() {
                        return None;
                    }
                    let join =
                        GetProcAddress(library, c"AvSetMmThreadCharacteristicsW".as_ptr().cast())?;
                    let revert = GetProcAddress(
                        library,
                        c"AvRevertMmThreadCharacteristics".as_ptr().cast(),
                    )?;
                    Some((
                        mem::transmute::<unsafe extern "system" fn() -> isize, Join>(join),
                        mem::transmute::<unsafe extern "system" fn() -> isize, Revert>(revert),
                    ))
                }
            })
            .as_ref()?;
        let mut task_index = 0;
        let task: Vec<_> = "Pro Audio".encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated task name and an out parameter on this thread.
        let raw_handle = unsafe { join(task.as_ptr(), &mut task_index) };
        (!raw_handle.is_null()).then_some(Self {
            handle: raw_handle,
            revert,
        })
    }
}

impl Drop for AudioClass {
    fn drop(&mut self) {
        // SAFETY: the handle stays with the worker or mixer that obtained it.
        unsafe { (self.revert)(self.handle) };
    }
}

static MIXER_TID: AtomicU32 = AtomicU32::new(0);
static MIXER_POLICY: OnceLock<MixerPolicy> = OnceLock::new();

pub(in crate::modules) fn note_mixer(thread: HANDLE, policy: MixerPolicy, applied: bool) {
    // SAFETY: the handle was passed to the title priority hook.
    let tid = unsafe { GetThreadId(thread) };
    if tid != 0 {
        MIXER_POLICY.get_or_init(|| policy);
        MIXER_TID.store(tid, Ordering::Release);
    }
    tracing::info!(
        tid,
        priority = policy.priority,
        applied,
        mmcss_requested = policy.mmcss,
        "title audio mixer priority"
    );
}

struct Mixer {
    _class: Option<AudioClass>,
    last_read: Cell<Option<Instant>>,
    sample_next_read: Cell<bool>,
}

thread_local! {
    static TID: u32 = unsafe { GetCurrentThreadId() };
    static MIXER: RefCell<Option<Mixer>> = const { RefCell::new(None) };
}

pub(super) fn mixer_read() {
    if MIXER_TID.load(Ordering::Acquire) != TID.with(|thread_id| *thread_id) {
        return;
    }
    MIXER.with(|mixer| {
        let mut mixer = mixer.borrow_mut();
        let mixer = mixer.get_or_insert_with(|| {
            let requested = MIXER_POLICY.get().is_some_and(|value| value.mmcss);
            let class = requested.then(AudioClass::pro_audio).flatten();
            tracing::info!(
                mmcss_requested = requested,
                mmcss_active = class.is_some(),
                "title audio mixer Pro Audio"
            );
            Mixer {
                _class: class,
                last_read: Cell::new(None),
                sample_next_read: Cell::new(true),
            }
        });
        if !mixer.sample_next_read.replace(false) {
            return;
        }
        let current_time = Instant::now();
        if let Some(latest) = mixer.last_read.replace(Some(current_time)) {
            let gap = current_time.saturating_duration_since(latest).as_micros() as u64;
            if (5_333..100_000).contains(&gap) {
                telemetry::MIXER_GAP.record(gap);
            }
        }
    });
}

/// The first advance after the mixer's own sleep samples each block once,
/// even when it advances many voices during that block.
pub(in crate::modules) fn mixer_pacer() {
    MIXER.with(|mixer| {
        if let Some(mixer) = mixer.borrow().as_ref() {
            mixer.sample_next_read.set(true);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_title_mixer_keeps_time_critical_and_requests_mmcss() {
        assert_eq!(
            mixer_policy(TITLE_MIX_WORKER, 15, None, Some("0")),
            Some(MixerPolicy {
                priority: 15,
                mmcss: true
            })
        );
        assert_eq!(mixer_policy(TITLE_MIX_WORKER, 2, None, None), None);
        assert_eq!(mixer_policy(0x43c_4140, 15, None, None), None);
    }

    #[test]
    fn mixer_override_precedes_demotion_and_leaves_mmcss_off() {
        assert_eq!(
            mixer_policy(TITLE_MIX_WORKER, 15, None, Some("1")),
            Some(MixerPolicy {
                priority: 1,
                mmcss: false
            })
        );
        assert_eq!(
            mixer_policy(TITLE_MIX_WORKER, 15, Some("0"), Some("1")),
            Some(MixerPolicy {
                priority: 0,
                mmcss: false
            })
        );
        assert_eq!(
            mixer_policy(TITLE_MIX_WORKER, 15, Some("invalid"), None),
            Some(MixerPolicy {
                priority: 15,
                mmcss: true
            })
        );
    }
}
