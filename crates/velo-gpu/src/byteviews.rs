//! Buffer shader resource views by byte offset.
//!
//! `ID3D12Device::CreateShaderResourceView` places a buffer view by element
//! and, on Microsoft's runtime, takes none that ends past the buffer's
//! first 4 GiB: it removes the device (DXGI_ERROR_INVALID_CALL), with or
//! without the debug layer, for raw, typed and structured views alike
//! (measured on D3D12Core 10.0.26100.9278 and on the Agility SDK's
//! 1.620.2; a raw view ending at byte
//! 0xFFFFFFC0 is taken, one ending at 0xFFFFFFF0 is not; unordered access
//! views are not held to it; vkd3d-proton takes any). A view inside a
//! host copy longer than 4 GiB needs a byte offset; the buffers of pieces
//! (`crate::pieces`) are far shorter.
//!
//! `ID3D12Device15::TryCreateShaderResourceView` with
//! `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET` places the view by a 64-bit
//! byte offset and size (Microsoft's `D3D12RevisedCreateViews.md`), is
//! taken anywhere in the buffer, and answers a view it refuses with an
//! error in place of the removal. It needs the Agility SDK's runtime
//! (`apps/velo` names it to the loader) and a driver that reports
//! `D3D12_OPTIONS22.CreateByteOffsetViewsSupported`. Where the device has
//! it every buffer view is made that way; where it has not (vkd3d-proton),
//! by element as before.
//!
//! `VELO_BYTE_VIEWS=0` makes every buffer view by element, as on a device
//! without them, so a device removal that goes with this path can be told
//! from one that does not (a view ending past 4 GiB is then refused again).

use crate::shows;
use std::env;
use std::ffi::c_void;
use std::ptr;
use std::sync::Once;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// `ID3D12Device15`.
const DEVICE15: GUID = GUID::from_u128(0x76cff76f_1e9b_4450_8cdc_34f1af788e5b);
/// `D3D12_FEATURE_D3D12_OPTIONS22`.
const OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);
/// `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET`.
const BYTE_OFFSET: D3D12_SRV_DIMENSION = D3D12_SRV_DIMENSION(12);
/// Maximum byte end offset accepted for element-based SRVs by the runtime
/// (0xFFFF_FFC0 works, 0xFFFF_FFF0 fails and removes the device without byte-offset views).
const LIMIT: u64 = 0xFFFF_FFC0;

/// `D3D12_SHADER_RESOURCE_VIEW_DESC` with its `D3D12_BUFFER_SRV_BYTE_OFFSET`.
#[repr(C)]
struct Desc {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    mapping: u32,
    offset: u64,
    size: u64,
    stride: u32,
    flags: D3D12_BUFFER_SRV_FLAGS,
}
const _: () = assert!(size_of::<Desc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());

type TryCreate = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const Desc,
    D3D12_CPU_DESCRIPTOR_HANDLE,
) -> HRESULT;

/// The device as `ID3D12Device15`, with its `TryCreateShaderResourceView`.
struct ByOffset {
    device: IUnknown,
    create: TryCreate,
}
// SAFETY: a D3D12 device is free-threaded.
unsafe impl Send for ByOffset {}
// SAFETY: as above.
unsafe impl Sync for ByOffset {}

#[cold]
#[inline(never)]
fn warn_once(finished: &AtomicBool, once: &Once, callback: impl FnOnce()) {
    once.call_once(callback);
    finished.store(true, Ordering::Relaxed);
}

static BY_OFFSET: OnceLock<Option<ByOffset>> = OnceLock::new();

/// Asked of the host device once, and said.
#[inline]
fn by_offset(device: &ID3D12Device) -> Option<&'static ByOffset> {
    if let Some(b) = BY_OFFSET.get() {
        return b.as_ref();
    }
    by_offset_init(device)
}

#[cold]
#[inline(never)]
fn by_offset_init(device: &ID3D12Device) -> Option<&'static ByOffset> {
    BY_OFFSET
        .get_or_init(|| {
            if env::var("VELO_BYTE_VIEWS").is_ok_and(|v| matches!(v.trim(), "0" | "off")) {
                tracing::info!(
                    "buffer views by byte offset: off (VELO_BYTE_VIEWS=0), every buffer view is made by element"
                );
                return None;
            }
            // `D3D12_FEATURE_DATA_D3D12_OPTIONS22`: BOOL ShaderExecutionReorderingActuallyReorders,
            // BOOL CreateByteOffsetViewsSupported, UINT Max1DDispatchSize, UINT Max1DDispatchMeshSize.
            let mut options = [0i32; 4];
            // SAFETY: writes `options` of the given size.
            let asked =
                unsafe { device.CheckFeatureSupport(OPTIONS22, options.as_mut_ptr().cast(), size_of_val(&options) as u32) };
            let supported = asked.is_ok() && options[1] != 0;
            let mut raw_value: *mut c_void = ptr::null_mut();
            // SAFETY: a live device; `raw` takes a reference of its own.
            let device15 = unsafe { device.query(&DEVICE15, &mut raw_value) }
                .ok()
                .ok()
                .filter(|()| !raw_value.is_null())
                // SAFETY: the reference `query` gave.
                .map(|()| unsafe { IUnknown::from_raw(raw_value) });
            tracing::info!(
                device15 = device15.is_some(),
                asked = ?asked.as_ref().err(),
                supported,
                "buffer views by byte offset (ID3D12Device15, D3D12_OPTIONS22): without them a view ending past a \
                 buffer's first 4 GiB is refused by Microsoft's runtime, which removes the device"
            );
            let device = device15.filter(|_| supported)?;
            // `ID3D12Device15` adds RegisterTrimNotificationCallback,
            // UnregisterTrimNotificationCallback and then
            // TryCreateShaderResourceView to `ID3D12Device14`'s methods.
            let index = size_of::<ID3D12Device14_Vtbl>() / size_of::<usize>() + 2;
            // SAFETY: a COM object's first word is its table of methods,
            // which for this interface has more than `index` entries.
            let create = unsafe { *(*device.as_raw().cast::<*const TryCreate>()).add(index) };
            Some(ByOffset { device, create })
        })
        .as_ref()
}

impl ByOffset {
    fn create_view(
        &self,
        buffer: &ID3D12Resource,
        descriptor: &D3D12_SHADER_RESOURCE_VIEW_DESC,
        displacement: u64,
        size: u64,
        raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE,
    ) -> HRESULT {
        // SAFETY: both callers pass buffer views.
        let resource_view = unsafe { descriptor.Anonymous.Buffer };
        let by_bytes = Desc {
            format: descriptor.Format,
            dimension: BYTE_OFFSET,
            mapping: descriptor.Shader4ComponentMapping,
            offset: displacement,
            size,
            stride: resource_view.StructureByteStride,
            flags: resource_view.Flags,
        };
        // SAFETY: the device's own method, a live buffer, and a slot of ours.
        let result =
            unsafe { (self.create)(self.device.as_raw(), buffer.as_raw(), &by_bytes, raw_handle) };
        if result.is_ok() {
            shows::wrote(raw_handle, Some(buffer), "as a buffer view");
        }
        result
    }
}

/// Use the title view's exact starting byte in a host buffer whose element
/// grid does not match. Keep the view within the resource and let the
/// runtime check the format's byte alignment.
pub(crate) fn try_srv_at(
    device: &ID3D12Device,
    buffer: &ID3D12Resource,
    descriptor: &D3D12_SHADER_RESOURCE_VIEW_DESC,
    element: u64,
    base: u64,
    width: u64,
    raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE,
) -> bool {
    let Some(device) = by_offset(device).filter(|_| element != 0) else {
        return false;
    };
    // SAFETY: the caller passes a buffer view.
    let resource_view = unsafe { descriptor.Anonymous.Buffer };
    let Some(displacement) = resource_view
        .FirstElement
        .checked_mul(element)
        .and_then(|begin| base.checked_add(begin))
    else {
        return false;
    };
    let total =
        u64::from(resource_view.NumElements).min(width.saturating_sub(displacement) / element);
    total > 0
        && device
            .create_view(
                buffer,
                descriptor,
                displacement,
                total * element,
                raw_handle,
            )
            .is_ok()
}

/// Returns `Some(end)` when an element-based buffer view exceeds the 4 GiB runtime limit ([`LIMIT`]).
fn element_view_end(first_element: u64, number_elements: u32, element: u64) -> Option<u64> {
    if element == 0 {
        return None;
    }
    let finish = first_element
        .saturating_add(u64::from(number_elements))
        .saturating_mul(element);
    (finish > LIMIT).then_some(finish)
}

/// Builds a safe null-resource buffer SRV descriptor preserving `Format`,
/// `StructureByteStride`, and `Flags` while resetting `FirstElement = 0` and `NumElements = 1`.
fn safe_null_buffer_desc(
    descriptor: &D3D12_SHADER_RESOURCE_VIEW_DESC,
) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    // SAFETY: the caller's view is a buffer's.
    let resource_view = unsafe { descriptor.Anonymous.Buffer };
    let mut safe_descriptor = *descriptor;
    safe_descriptor.Anonymous = D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
        Buffer: D3D12_BUFFER_SRV {
            FirstElement: 0,
            NumElements: 1,
            StructureByteStride: resource_view.StructureByteStride,
            Flags: resource_view.Flags,
        },
    };
    safe_descriptor
}

/// The buffer view `desc` (dimension BUFFER) of `buffer` into the slot `at`:
/// by byte offset where the device has it, else by element. `element` is the
/// bytes of one of its elements (4 for a raw view, the stride of a
/// structured one, the format's size of a typed one). A view the runtime
/// refuses writes a null buffer view, says so once, and returns.
pub(crate) fn srv(
    device: &ID3D12Device,
    buffer: &ID3D12Resource,
    desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
    element: u64,
    raw_handle: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let Some(by_offset) = by_offset(device).filter(|_| element > 0) else {
        // Without byte-offset views (e.g. RDNA 2 or VELO_BYTE_VIEWS=0), views ending past the
        // buffer's first 4 GiB are rejected by Microsoft's runtime and remove the device.
        // SAFETY: the caller's view is a buffer's.
        let view = unsafe { desc.Anonymous.Buffer };
        if let Some(end) = element_view_end(view.FirstElement, view.NumElements, element) {
            static DONE: AtomicBool = AtomicBool::new(false);
            static SAID: Once = Once::new();
            if !DONE.load(Ordering::Relaxed) {
                warn_once(&DONE, &SAID, || {
                    tracing::warn!(
                        end = format_args!("{end:#x}"),
                        first = view.FirstElement,
                        count = view.NumElements,
                        element,
                        "buffer view by element ending past 4 GiB (no byte offset views on this device): made null (said once)"
                    );
                });
            }
            let safe_descriptor = safe_null_buffer_desc(desc);
            // SAFETY: a null view of the same kind into a slot of a heap of ours.
            unsafe { device.CreateShaderResourceView(None, Some(&safe_descriptor), raw_handle) };
            shows::wrote(raw_handle, None, "as a null buffer view");
            return;
        }
        // SAFETY: a live buffer and a slot of a heap of ours.
        unsafe { device.CreateShaderResourceView(buffer, Some(desc), raw_handle) };
        shows::wrote(raw_handle, Some(buffer), "as a buffer view");
        return;
    };
    // SAFETY: the caller's view is a buffer's.
    let view = unsafe { desc.Anonymous.Buffer };
    let offset = view.FirstElement * element;
    let size = u64::from(view.NumElements) * element;
    let made = by_offset.create_view(buffer, desc, offset, size, raw_handle);
    if made.is_err() {
        static DONE: AtomicBool = AtomicBool::new(false);
        static SAID: Once = Once::new();
        if !DONE.load(Ordering::Relaxed) {
            warn_once(&DONE, &SAID, || {
                tracing::warn!(
                    error = %windows::core::Error::from(made),
                    format = desc.Format.0,
                    offset = format_args!("{offset:#x}"),
                    size = format_args!("{size:#x}"),
                    stride = view.StructureByteStride,
                    flags = view.Flags.0,
                    "buffer view by byte offset: refused, writing null view"
                );
            });
        }
        let safe_descriptor = safe_null_buffer_desc(desc);
        // SAFETY: a slot of our heap; a null resource is allowed with a desc.
        unsafe {
            device.CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&safe_descriptor),
                raw_handle,
            )
        };
        shows::wrote(raw_handle, None, "null after refused byteview");
    }
}
