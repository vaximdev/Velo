//! Windows spatial-audio diagnostics and 5.1 Side->Back channel remap (#275).
//! On 6-channel Windows 5.1 endpoints configured as Back L/R (`dwChannelMask == 0x3F`,
//! no Side speakers), Windows Sonic/Spatial Audio discards `AudioObjectType_SideLeft` (0x20)
//! and `AudioObjectType_SideRight` (0x40) unless relabeled to `BackLeft` (0x80) / `BackRight` (0x100).
//! Stereo, 5.1-side (0x60F), 7.1 (0x63F), and Atmos/Spatial endpoints are left untouched.

use std::cell::{Cell, RefCell};
use std::env;
use std::mem;
use std::mem::{ManuallyDrop, offset_of};
use std::ptr;
use std::slice;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use windows::Win32;

use windows::Win32::Media::Audio::{
    IAudioClient, IAudioClient_Vtbl, IMMDevice_Vtbl, ISpatialAudioClient, ISpatialAudioClient_Vtbl,
    ISpatialAudioObjectBase_Vtbl, ISpatialAudioObjectRenderStream,
    ISpatialAudioObjectRenderStream_Vtbl, ISpatialAudioObjectRenderStreamBase_Vtbl,
    SpatialAudioObjectRenderStreamActivationParams, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::{Com::StructuredStorage::PROPVARIANT, Variant::VT_BLOB};
use windows::core::{GUID, Interface};

use super::{E_FAIL, Hook, Obj, release, table};
use crate::modules::audio::telemetry;

type Activate =
    unsafe extern "system" fn(Obj, *const GUID, u32, *const PROPVARIANT, *mut Obj) -> i32;
type ActivateStream =
    unsafe extern "system" fn(Obj, *const PROPVARIANT, *const GUID, *mut Obj) -> i32;
type Begin = unsafe extern "system" fn(Obj, *mut u32, *mut u32) -> i32;
type End = unsafe extern "system" fn(Obj) -> i32;
type ActivateObject = unsafe extern "system" fn(Obj, i32, *mut Obj) -> i32;
type GetBuffer = unsafe extern "system" fn(Obj, *mut *mut u8, *mut u32) -> i32;
type AddRef = unsafe extern "system" fn(Obj) -> u32;
type MixFormat = unsafe extern "system" fn(Obj, *mut *mut WAVEFORMATEX) -> i32;

const ACTIVATE: usize = offset_of!(IMMDevice_Vtbl, Activate) / size_of::<usize>();
const ACTIVATE_STREAM: usize =
    offset_of!(ISpatialAudioClient_Vtbl, ActivateSpatialAudioStream) / size_of::<usize>();
const MIX_FORMAT: usize = offset_of!(IAudioClient_Vtbl, GetMixFormat) / size_of::<usize>();
const BEGIN: usize = offset_of!(
    ISpatialAudioObjectRenderStreamBase_Vtbl,
    BeginUpdatingAudioObjects
) / size_of::<usize>();
const ACTIVATE_OBJECT: usize = offset_of!(
    ISpatialAudioObjectRenderStream_Vtbl,
    ActivateSpatialAudioObject
) / size_of::<usize>();
const GET_BUFFER: usize = offset_of!(ISpatialAudioObjectBase_Vtbl, GetBuffer) / size_of::<usize>();
const END: usize = offset_of!(
    ISpatialAudioObjectRenderStreamBase_Vtbl,
    EndUpdatingAudioObjects
) / size_of::<usize>();

static DEVICE: Hook = Hook::new();
static CLIENT: Hook = Hook::new();
static STREAM_BEGIN: Hook = Hook::new();
static STREAM_END: Hook = Hook::new();
static STREAM_OBJECT: Hook = Hook::new();
static OBJECT_BUFFER: Hook = Hook::new();

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SPEAKER_51_BACK_MASK: u32 = 0x3F;
const AUDIO_OBJECT_SIDE_LEFT: i32 = 0x20;
const AUDIO_OBJECT_SIDE_RIGHT: i32 = 0x40;
const AUDIO_OBJECT_BACK_LEFT: i32 = 0x80;
const AUDIO_OBJECT_BACK_RIGHT: i32 = 0x100;
const AUDIO_OBJECT_SIDES: i32 = AUDIO_OBJECT_SIDE_LEFT | AUDIO_OBJECT_SIDE_RIGHT;
const AUDIO_OBJECT_BACKS: i32 = AUDIO_OBJECT_BACK_LEFT | AUDIO_OBJECT_BACK_RIGHT;
const MAX_ACTIVATION_BLOB_BYTES: usize = 64 * 1024;

fn is_51_back_endpoint(channels: u16, format_tag: u16, cb_size: u16, channel_mask: u32) -> bool {
    channels == 6
        && format_tag == WAVE_FORMAT_EXTENSIBLE
        && cb_size >= 22
        && channel_mask == SPEAKER_51_BACK_MASK
}

fn remap_static_mask_for_51_back(bit_mask: i32, endpoint_is_51_back: bool) -> Option<i32> {
    if endpoint_is_51_back
        && (bit_mask & AUDIO_OBJECT_SIDES) == AUDIO_OBJECT_SIDES
        && (bit_mask & AUDIO_OBJECT_BACKS) == 0
    {
        Some((bit_mask & !AUDIO_OBJECT_SIDES) | AUDIO_OBJECT_BACKS)
    } else {
        None
    }
}

fn remap_object_kind_for_51_back(category: i32, relabeled: bool) -> i32 {
    if !relabeled {
        return category;
    }
    match category {
        AUDIO_OBJECT_SIDE_LEFT => AUDIO_OBJECT_BACK_LEFT,
        AUDIO_OBJECT_SIDE_RIGHT => AUDIO_OBJECT_BACK_RIGHT,
        another => another,
    }
}

fn remap_51_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !env::var("VELO_AUDIO_51_REMAP").ok().is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false"
            )
        })
    })
}

fn pcm_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED
        .get_or_init(|| env::var("VELO_AUDIO_SPATIAL_PCM").is_ok_and(|value| value.trim() == "1"))
}

// The rates are looked up at activation and when the render thread starts
// updating a stream. The small ring is bounded even across endpoint changes.
struct RecentRates {
    values: [(usize, u32); 8],
    next: usize,
}

impl RecentRates {
    const fn new() -> Mutex<Self> {
        Mutex::new(Self {
            values: [(0, 0); 8],
            next: 0,
        })
    }

    fn insert(&mut self, object: Obj, rate: u32) {
        let lookup_key = object as usize;
        if let Some(record) = self
            .values
            .iter_mut()
            .find(|(identifier, _)| *identifier == lookup_key)
        {
            record.1 = rate;
        } else {
            self.values[self.next] = (lookup_key, rate);
            self.next = (self.next + 1) % self.values.len();
        }
    }

    fn get(&self, object: Obj) -> u32 {
        self.values
            .iter()
            .find(|(identifier, _)| *identifier == object as usize)
            .map_or(0, |(_, rate)| *rate)
    }
}

struct RecentFlags {
    values: [(usize, bool); 8],
    next: usize,
}

impl RecentFlags {
    const fn new() -> Mutex<Self> {
        Mutex::new(Self {
            values: [(0, false); 8],
            next: 0,
        })
    }

    fn set(&mut self, object: Obj, value: bool) {
        let lookup_key = object as usize;
        if let Some(record) = self
            .values
            .iter_mut()
            .find(|(identifier, _)| *identifier == lookup_key)
        {
            record.1 = value;
        } else {
            self.values[self.next] = (lookup_key, value);
            self.next = (self.next + 1) % self.values.len();
        }
    }

    fn get(&self, object: Obj) -> bool {
        self.values
            .iter()
            .find(|(identifier, _)| *identifier == object as usize)
            .is_some_and(|(_, value)| *value)
    }
}

static ENDPOINT_RATE: Mutex<RecentRates> = RecentRates::new();
static ENDPOINT_IS_51_BACK: Mutex<RecentFlags> = RecentFlags::new();
static STREAM_RATE: Mutex<RecentRates> = RecentRates::new();
static RELABELED_STREAMS: Mutex<RecentFlags> = RecentFlags::new();

pub(super) fn install(device: Obj) -> bool {
    // SAFETY: the probe passes its live IMMDevice.
    DEVICE.install(
        unsafe { table(device) },
        ACTIVATE,
        activate as Activate as usize,
    )
}

unsafe extern "system" fn activate(
    object: Obj,
    interface_id: *const GUID,
    context: u32,
    parameters: *const PROPVARIANT,
    output: *mut Obj,
) -> i32 {
    // SAFETY: this hook is installed only on IMMDevice::Activate.
    unsafe {
        let Some(address) = DEVICE.original(table(object)) else {
            return E_FAIL.0;
        };
        let initial = mem::transmute::<usize, Activate>(address);
        let status_code = initial(object, interface_id, context, parameters, output);
        if status_code >= 0
            && interface_id.as_ref() == Some(&ISpatialAudioClient::IID)
            && !output.is_null()
            && !(*output).is_null()
        {
            let details = endpoint_info(initial, object, context);
            ENDPOINT_RATE
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(*output, details.rate);
            ENDPOINT_IS_51_BACK
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .set(*output, details.is_51_back);
            if !CLIENT.install(
                table(*output),
                ACTIVATE_STREAM,
                activate_stream as ActivateStream as usize,
            ) {
                tracing::warn!("audio spatial client: diagnostics hook unavailable");
            }
        }
        status_code
    }
}

#[derive(Clone, Copy, Default)]
struct EndpointInfo {
    rate: u32,
    is_51_back: bool,
}

unsafe fn endpoint_info(activate: Activate, device: Obj, context: u32) -> EndpointInfo {
    let mut audio_client = ptr::null_mut();
    // SAFETY: GetMixFormat on an IAudioClient from this same endpoint.
    unsafe {
        if activate(
            device,
            &IAudioClient::IID,
            context,
            ptr::null(),
            &mut audio_client,
        ) < 0
            || audio_client.is_null()
        {
            return EndpointInfo::default();
        }
        let mix_format = mem::transmute::<usize, MixFormat>(*table(audio_client).add(MIX_FORMAT));
        let mut format = ptr::null_mut();
        let details = if mix_format(audio_client, &mut format) >= 0 && !format.is_null() {
            let rate = (*format).nSamplesPerSec;
            let channels = (*format).nChannels;
            let marker = (*format).wFormatTag;
            let cb_size = (*format).cbSize;
            let bit_mask = if marker == WAVE_FORMAT_EXTENSIBLE && cb_size >= 22 {
                let ext = format.cast::<WAVEFORMATEXTENSIBLE>();
                std::ptr::addr_of!((*ext).dwChannelMask).read_unaligned()
            } else {
                0
            };
            EndpointInfo {
                rate,
                is_51_back: is_51_back_endpoint(channels, marker, cb_size, bit_mask),
            }
        } else {
            EndpointInfo::default()
        };
        if !format.is_null() {
            Win32::System::Com::CoTaskMemFree(Some(format.cast()));
        }
        release(audio_client);
        details
    }
}

#[derive(Default)]
struct Format {
    rate: u32,
    channels: u16,
    bits: u16,
    tag: u16,
    static_objects: u32,
    min_dynamic: u32,
    max_dynamic: u32,
}

unsafe fn stream_format(parameters: *const PROPVARIANT) -> Option<Format> {
    // SAFETY: a successful call for the ordinary render stream on this
    // interface accepts a VT_BLOB with the documented activation parameters.
    unsafe {
        let parameters = &*parameters.as_ref()?.Anonymous.Anonymous;
        if parameters.vt != VT_BLOB {
            return None;
        }
        let blob = parameters.Anonymous.blob;
        if (blob.cbSize as usize) < size_of::<SpatialAudioObjectRenderStreamActivationParams>()
            || blob.pBlobData.is_null()
        {
            return None;
        }
        let activation = blob
            .pBlobData
            .cast::<SpatialAudioObjectRenderStreamActivationParams>();
        let wave = std::ptr::addr_of!((*activation).ObjectFormat)
            .read_unaligned()
            .as_ref()?;
        Some(Format {
            rate: wave.nSamplesPerSec,
            channels: wave.nChannels,
            bits: wave.wBitsPerSample,
            tag: wave.wFormatTag,
            static_objects: ((*activation).StaticObjectTypeMask.0 as u32).count_ones(),
            min_dynamic: (*activation).MinDynamicObjectCount,
            max_dynamic: (*activation).MaxDynamicObjectCount,
        })
    }
}

/// Attempts to copy a `VT_BLOB` activation `PROPVARIANT` and remap `SideLeft|SideRight`
/// (`0x60`) to `BackLeft|BackRight` (`0x180`) for 6-channel `0x3F` 5.1 endpoints (#275).
/// Returns `(copied_blob_storage, non_dropping_propvariant_copy, orig_mask, new_mask)`.
unsafe fn try_build_51_back_params(
    parameters: *const PROPVARIANT,
    endpoint_is_51_back: bool,
) -> Option<(Vec<u8>, ManuallyDrop<PROPVARIANT>, i32, i32)> {
    if !endpoint_is_51_back || !remap_51_enabled() {
        return None;
    }
    // SAFETY: inspect caller's PROPVARIANT blob without taking ownership.
    unsafe {
        let raw_value = parameters.as_ref()?;
        let nested = &*raw_value.Anonymous.Anonymous;
        if nested.vt != VT_BLOB {
            return None;
        }
        let blob = nested.Anonymous.blob;
        let length = blob.cbSize as usize;
        if length < size_of::<SpatialAudioObjectRenderStreamActivationParams>()
            || length > MAX_ACTIVATION_BLOB_BYTES
            || blob.pBlobData.is_null()
        {
            return None;
        }
        let mask_offset = offset_of!(
            SpatialAudioObjectRenderStreamActivationParams,
            StaticObjectTypeMask
        );
        let orig_mask = blob
            .pBlobData
            .add(mask_offset)
            .cast::<i32>()
            .read_unaligned();
        let new_mask = remap_static_mask_for_51_back(orig_mask, true)?;

        let mut duplicate = slice::from_raw_parts(blob.pBlobData, length).to_vec();
        duplicate
            .as_mut_ptr()
            .add(mask_offset)
            .cast::<i32>()
            .write_unaligned(new_mask);

        // Shallow bit-copy wrapped in `ManuallyDrop` so `PropVariantClear` NEVER runs
        // on our stack copy (the original caller owns the real PROPVARIANT; `copy` owns
        // the temporary blob buffer for the duration of `original(...)`).
        let mut modified = ManuallyDrop::new(ptr::read(raw_value));
        (*modified.Anonymous.Anonymous).Anonymous.blob.pBlobData = duplicate.as_mut_ptr();
        Some((duplicate, modified, orig_mask, new_mask))
    }
}

unsafe extern "system" fn activate_stream(
    object: Obj,
    parameters: *const PROPVARIANT,
    interface_id: *const GUID,
    output: *mut Obj,
) -> i32 {
    // SAFETY: this hook is installed only on ISpatialAudioClient's slot.
    unsafe {
        let Some(address) = CLIENT.original(table(object)) else {
            return E_FAIL.0;
        };
        let initial = mem::transmute::<usize, ActivateStream>(address);
        let is_render_stream = interface_id.as_ref() == Some(&ISpatialAudioObjectRenderStream::IID);
        let endpoint_is_51_back = is_render_stream
            && ENDPOINT_IS_51_BACK
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(object);

        let mut relabeled = false;
        let mut mask_remap: Option<(i32, i32)> = None;
        let status_code = if let Some((_blob_storage, modified, orig_mask, new_mask)) =
            try_build_51_back_params(parameters, endpoint_is_51_back)
        {
            let relabeled_hr = initial(object, &*modified, interface_id, output);
            if relabeled_hr >= 0 {
                relabeled = true;
                mask_remap = Some((orig_mask, new_mask));
                relabeled_hr
            } else {
                tracing::warn!(
                    hresult = format_args!("{:#010x}", relabeled_hr as u32),
                    orig_mask = format_args!("{orig_mask:#x}"),
                    new_mask = format_args!("{new_mask:#x}"),
                    "audio spatial stream: 5.1 Side->Back relabeled activation failed; falling back to original mask"
                );
                initial(object, parameters, interface_id, output)
            }
        } else {
            initial(object, parameters, interface_id, output)
        };

        if status_code >= 0 && is_render_stream && !output.is_null() && !(*output).is_null() {
            let format = stream_format(parameters).unwrap_or_default();
            let endpoint_rate = ENDPOINT_RATE
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(object);
            STREAM_RATE
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(*output, format.rate);
            RELABELED_STREAMS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .set(*output, relabeled);
            let end_hooked = STREAM_END.install(table(*output), END, end as End as usize);
            let observed =
                end_hooked && STREAM_BEGIN.install(table(*output), BEGIN, begin as Begin as usize);
            let need_object_hook = relabeled || (observed && pcm_enabled());
            let object_hooked = need_object_hook
                && STREAM_OBJECT.install(
                    table(*output),
                    ACTIVATE_OBJECT,
                    activate_object as ActivateObject as usize,
                );
            if relabeled && !object_hooked {
                tracing::warn!(
                    "audio spatial stream: 5.1 Side->Back ActivateSpatialAudioObject hook unavailable"
                );
            }
            let pcm_observed = observed && pcm_enabled() && object_hooked;
            tracing::info!(
                stream_rate = format.rate,
                endpoint_rate,
                channels = format.channels,
                bits = format.bits,
                format_tag = format.tag,
                static_objects = format.static_objects,
                min_dynamic = format.min_dynamic,
                max_dynamic = format.max_dynamic,
                endpoint_is_51_back,
                relabeled_51_back = relabeled,
                remapped_mask = ?mask_remap.map(|(from, to)| format!("{from:#x}->{to:#x}")),
                observed,
                pcm_observed,
                "audio spatial stream activated"
            );
        }
        status_code
    }
}

unsafe extern "system" fn activate_object(object: Obj, category: i32, output: *mut Obj) -> i32 {
    // SAFETY: installed only on the recognized spatial render-stream slot.
    unsafe {
        let Some(address) = STREAM_OBJECT.original(table(object)) else {
            return E_FAIL.0;
        };
        let initial = mem::transmute::<usize, ActivateObject>(address);
        let relabeled = RELABELED_STREAMS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(object);
        let effective_kind = remap_object_kind_for_51_back(category, relabeled);
        let status_code = initial(object, effective_kind, output);
        if status_code >= 0
            && pcm_enabled()
            && !output.is_null()
            && !(*output).is_null()
            && !OBJECT_BUFFER.install(table(*output), GET_BUFFER, get_buffer as GetBuffer as usize)
        {
            tracing::warn!("audio spatial object: PCM diagnostic hook unavailable");
        }
        status_code
    }
}

struct ObjectBuffer {
    object: Obj,
    data: *const u8,
    len: usize,
}

impl Drop for ObjectBuffer {
    fn drop(&mut self) {
        // SAFETY: GetBuffer retained the object with AddRef on this thread.
        unsafe { release(self.object) };
    }
}

const MAX_OBJECTS: usize = 64;
const MAX_OBJECT_BYTES: usize = 16 * 1024;

struct PcmUpdate {
    stream: Obj,
    buffers: [Option<ObjectBuffer>; MAX_OBJECTS],
    incomplete: bool,
}

thread_local! {
    static PCM_UPDATE: RefCell<Option<PcmUpdate>> = const { RefCell::new(None) };
}

unsafe extern "system" fn get_buffer(obj: Obj, payload: *mut *mut u8, length: *mut u32) -> i32 {
    // SAFETY: from ISpatialAudioObject::GetBuffer, with its original arguments.
    let status_code = unsafe {
        let Some(address) = OBJECT_BUFFER.original(table(obj)) else {
            return E_FAIL.0;
        };
        let initial = mem::transmute::<usize, GetBuffer>(address);
        initial(obj, payload, length)
    };
    PCM_UPDATE.with(|cell| {
        let mut update = cell.borrow_mut();
        let Some(update) = update.as_mut() else {
            return;
        };
        if status_code < 0 || payload.is_null() || length.is_null() {
            update.incomplete = true;
            return;
        }
        // SAFETY: successful GetBuffer initializes both outputs.
        let (payload, length) = unsafe { (payload.read(), length.read() as usize) };
        if payload.is_null() || length == 0 || length > MAX_OBJECT_BYTES {
            update.incomplete = true;
            return;
        }
        if let Some(same) = update
            .buffers
            .iter_mut()
            .flatten()
            .find(|buffer| buffer.object == obj)
        {
            same.data = payload;
            same.len = length;
        } else if let Some(slot) = update.buffers.iter_mut().find(|slot| slot.is_none()) {
            // SAFETY: IUnknown::AddRef in slot 1 retains the object until End.
            unsafe { mem::transmute::<usize, AddRef>(*table(obj).add(1))(obj) };
            *slot = Some(ObjectBuffer {
                object: obj,
                data: payload,
                len: length,
            });
        } else {
            update.incomplete = true;
        }
    });
    status_code
}

#[derive(Clone, Copy)]
struct Cycle {
    stream: Obj,
    rate: u32,
    begin: Instant,
    period_us: u64,
    in_update: bool,
}

thread_local! {
    static CYCLE: Cell<Option<Cycle>> = const { Cell::new(None) };
}

fn period_us(rate: u32, frames: u32) -> u64 {
    (u64::from(frames) * 1_000_000)
        .checked_div(u64::from(rate))
        .unwrap_or(0)
}

unsafe extern "system" fn begin(object: Obj, available: *mut u32, frames: *mut u32) -> i32 {
    // SAFETY: the original and the out parameters belong to this COM method.
    let status_code = unsafe {
        let Some(address) = STREAM_BEGIN.original(table(object)) else {
            return E_FAIL.0;
        };
        let initial = mem::transmute::<usize, Begin>(address);
        initial(object, available, frames)
    };
    if status_code < 0 {
        telemetry::SPATIAL_BEGIN_ERROR.hit();
        return status_code;
    }
    if frames.is_null() {
        return status_code;
    }
    // SAFETY: the successful call initialized the frame count.
    let frames = unsafe { frames.read() };
    telemetry::SPATIAL_UPDATES.hit();
    if frames == 0 {
        telemetry::SPATIAL_ZERO_FRAMES.hit();
    }
    if pcm_enabled() {
        let following = PcmUpdate {
            stream: object,
            buffers: [const { None }; MAX_OBJECTS],
            incomplete: false,
        };
        let previous = PCM_UPDATE.with(|cell| cell.replace(Some(following)));
        drop(previous);
    }
    let current_time = Instant::now();
    CYCLE.with(|cell| {
        let same = cell.get().filter(|item| item.stream == object);
        let rate = same.map_or_else(
            || {
                STREAM_RATE
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(object)
            },
            |this_same| this_same.rate,
        );
        if let Some(previous) = same {
            let gap = current_time
                .saturating_duration_since(previous.begin)
                .as_micros() as u64;
            if previous.period_us != 0 && gap > previous.period_us * 3 / 2 && gap < 1_000_000 {
                telemetry::SPATIAL_GAP.record(gap);
            }
        }
        let period_us = period_us(rate, frames);
        cell.set(Some(Cycle {
            stream: object,
            rate,
            begin: current_time,
            period_us,
            in_update: true,
        }));
    });
    status_code
}

unsafe extern "system" fn end(object: Obj) -> i32 {
    let pcm = if pcm_enabled() {
        PCM_UPDATE.with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.as_ref().is_some_and(|cycle| cycle.stream == object) {
                slot.take()
            } else {
                None
            }
        })
    } else {
        None
    };
    // GetBuffer's pointer is valid only until End. Sample only completed
    // application writes in this opt-in diagnostic, before calling End.
    let zero = pcm
        .as_ref()
        .filter(|update| !update.incomplete && update.buffers[0].is_some())
        .map(|update| {
            update.buffers.iter().flatten().all(|buffer| {
                // SAFETY: this is the active pass, and GetBuffer supplied this
                // bounded range. Retained objects stay alive through End.
                unsafe { slice::from_raw_parts(buffer.data, buffer.len) }
                    .iter()
                    .all(|&byte| byte == 0)
            })
        });
    // SAFETY: this hook is installed only on the base render stream end slot.
    let status_code = unsafe {
        let Some(address) = STREAM_END.original(table(object)) else {
            return E_FAIL.0;
        };
        let initial = mem::transmute::<usize, End>(address);
        initial(object)
    };
    drop(pcm);
    if let Some(zero) = zero.filter(|_| status_code >= 0) {
        telemetry::SPATIAL_PCM_OBSERVED.hit();
        if zero {
            telemetry::SPATIAL_PCM_ZERO.hit();
        }
    }
    if status_code < 0 {
        telemetry::SPATIAL_END_ERROR.hit();
    }
    CYCLE.with(|cell| {
        if let Some(mut cycle) = cell
            .get()
            .filter(|item| item.stream == object && item.in_update)
        {
            let elapsed = cycle.begin.elapsed().as_micros() as u64;
            if cycle.period_us != 0 && elapsed > cycle.period_us {
                telemetry::SPATIAL_LATE_UPDATE.record(elapsed);
            }
            cycle.in_update = false;
            cell.set(Some(cycle));
        }
    });
    status_code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_period_comes_from_the_stream_format_and_frames() {
        assert_eq!(period_us(48_000, 480), 10_000);
        assert_eq!(period_us(44_100, 441), 10_000);
        assert_eq!(period_us(48_000, 0), 0);
        assert_eq!(period_us(0, 480), 0);
    }

    #[test]
    fn endpoint_51_back_detection_matches_only_6ch_0x3f_extensible() {
        // Stereo (2ch, 0x3) -> untouched.
        assert!(!is_51_back_endpoint(2, WAVE_FORMAT_EXTENSIBLE, 22, 0x3));
        // Standard Windows 5.1 back-channel layout (6ch, 0x3F) -> matches.
        assert!(is_51_back_endpoint(6, WAVE_FORMAT_EXTENSIBLE, 22, 0x3F));
        assert!(is_51_back_endpoint(6, WAVE_FORMAT_EXTENSIBLE, 40, 0x3F));
        // 5.1 side-channel layout (6ch, 0x60F) -> untouched.
        assert!(!is_51_back_endpoint(6, WAVE_FORMAT_EXTENSIBLE, 22, 0x60F));
        // 7.1 surround (8ch, 0x63F) -> untouched.
        assert!(!is_51_back_endpoint(8, WAVE_FORMAT_EXTENSIBLE, 22, 0x63F));
        // Non-extensible PCM or truncated cbSize -> untouched.
        assert!(!is_51_back_endpoint(6, 1, 22, 0x3F));
        assert!(!is_51_back_endpoint(6, WAVE_FORMAT_EXTENSIBLE, 18, 0x3F));
    }

    #[test]
    fn static_mask_and_object_remap_preserve_stereo_51_side_and_71() {
        // 5.1 static mask with FL|FR|FC|LFE|SideL|SideR (0x7F) on 0x3F endpoint -> remaps 0x60 -> 0x180 (0x19F).
        let mask_51_side = 0x02 | 0x04 | 0x08 | 0x10 | AUDIO_OBJECT_SIDES;
        let expected_51_back = 0x02 | 0x04 | 0x08 | 0x10 | AUDIO_OBJECT_BACKS;
        assert_eq!(
            remap_static_mask_for_51_back(mask_51_side, true),
            Some(expected_51_back)
        );
        // Same mask on non-0x3F endpoint (stereo, 5.1-side 0x60F, 7.1 0x63F, Atmos) -> untouched.
        assert_eq!(remap_static_mask_for_51_back(mask_51_side, false), None);
        // 7.1 mask already containing BackL|BackR (0x180) -> untouched even if endpoint is 0x3F.
        let mask_71 = mask_51_side | AUDIO_OBJECT_BACKS;
        assert_eq!(remap_static_mask_for_51_back(mask_71, true), None);
        // Stereo / quad without both side bits -> untouched.
        assert_eq!(remap_static_mask_for_51_back(0x02 | 0x04, true), None);
        assert_eq!(
            remap_static_mask_for_51_back(0x02 | 0x04 | AUDIO_OBJECT_SIDE_LEFT, true),
            None
        );

        // Object activation remaps only SideL/SideR on relabeled streams.
        assert_eq!(
            remap_object_kind_for_51_back(AUDIO_OBJECT_SIDE_LEFT, true),
            AUDIO_OBJECT_BACK_LEFT
        );
        assert_eq!(
            remap_object_kind_for_51_back(AUDIO_OBJECT_SIDE_RIGHT, true),
            AUDIO_OBJECT_BACK_RIGHT
        );
        assert_eq!(remap_object_kind_for_51_back(0x02, true), 0x02); // FrontLeft
        assert_eq!(remap_object_kind_for_51_back(0x01, true), 0x01); // Dynamic
        assert_eq!(
            remap_object_kind_for_51_back(AUDIO_OBJECT_SIDE_LEFT, false),
            AUDIO_OBJECT_SIDE_LEFT
        );
        assert_eq!(
            remap_object_kind_for_51_back(AUDIO_OBJECT_SIDE_RIGHT, false),
            AUDIO_OBJECT_SIDE_RIGHT
        );
    }
}
