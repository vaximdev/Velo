//! Step 4B of the native `sga` layer: descriptor views and constant-buffer slot records.
//!
//! What an entry does itself (its device calls, its stores and the value it returns) is worked out
//! once by `effects`. The native entry performs that through the bridge; the live check compares it
//! with what the title's own body did, hearing the device calls through `sga_device_tap`.

use std::array;
use std::env;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::OnceLock;

use super::sga_device_tap::{Decode, DeviceCall, DeviceTap, device_slot};
use super::sga_record::{
    Baked, ContextClass, Drift, Fields, Memory, Named, ProcessMemory, compare_all, scalars,
};
use super::sga_step3::{load, prologue, store};
use super::sga_step4::{Report, SgaStep4Mode, cbv_record};

/// The variable that engages this batch: `check` or `native`, anything else leaves it off.
pub const ENV: &str = "VELO_SGA_STEP4B";

/// The mode `VELO_SGA_STEP4B` asks for.
pub fn mode_from_env() -> SgaStep4Mode {
    SgaStep4Mode::parse(env::var(ENV).ok().as_deref())
}

/// Image-relative addresses of the entries, the title functions they call and the globals they read.
pub mod title_rva {
    pub const SRV_CREATE: usize = 0x16_4ee0;
    pub const UAV_CREATE: usize = 0x164_75f0;
    pub const SAMPLER_CREATE: usize = 0x12b_9800;
    pub const PUBLISH_RECORD: usize = 0x4ec_c830;
    pub const RTV_CREATE: usize = 0xcc_2960;
    pub const DSV_CREATE: usize = 0x14a_6940;
    pub const GFX_CBV_SLOT_AT: usize = 0x4da_8e70;
    pub const COMPUTE_CBV_SLOT_AT: usize = 0x4e6_d0a0;
    pub const GFX_CBV_SLOT_AT_RING_ADDRESS: usize = 0x4da_8e40;
    pub const COMPUTE_CBV_SLOT_AT_RING_ADDRESS: usize = 0x4e6_cdf0;
    pub const GFX_CBV_SLOT_FROM_DATA: usize = 0x4d9_f510;
    pub const COMPUTE_CBV_SLOT_FROM_DATA: usize = 0x4ee_ccb0;
    pub const TEXTURE_DEFAULT_VIEW: usize = 0x555_eb70;
    pub const PLACED_SRV_CREATE: usize = 0x4ec_c800;
    pub const GFX_SRV_SLOT_BUFFER_AT: usize = 0x4d9_dce0;
    pub const COMPUTE_SRV_SLOT_BUFFER_AT: usize = 0x4e3_2500;
    pub const GFX_UAV_SLOT_BUFFER_AT: usize = 0xa7_1de0;
    pub const COMPUTE_UAV_SLOT_BUFFER_AT: usize = 0x511_f160;
    pub const GFX_SRV_SLOT_FROM_DATA: usize = 0x4d9_f200;
    pub const COMPUTE_SRV_SLOT_FROM_DATA: usize = 0x4ee_cb40;
    pub const BUFFER_CREATE: usize = 0x6_dc20;

    pub const RTV_HANDLE: usize = 0xcc_2a60;
    pub const DSV_HANDLE: usize = 0x14a_6a30;
    pub const GFX_RING_TAKE: usize = 0x4d9_f3e0;
    pub const COMPUTE_RING_TAKE: usize = 0x4e3_2420;
    pub const GFX_KEEP_CBV: usize = 0x6b10;
    pub const COMPUTE_KEEP_CBV: usize = 0x4_c8a0;
    pub const VIEW_FROM_INFO: usize = 0x4ec_c510;
    pub const GFX_KEEP_SRV: usize = 0x4430;
    pub const COMPUTE_KEEP_SRV: usize = 0x3_1190;
    pub const BUFFER_TAKE: usize = 0x247_4690;
    pub const BUFFER_GIVE_BACK: usize = 0x10_86b0;
    pub const CHECK_RESULT: usize = 0x4e9_b660;
    pub const VIEW_HANDLE: usize = 0x6_de60;

    pub const DEVICE: usize = 0x875_9d00;
    pub const SAMPLER_DISTANCE: usize = 0x75e_7010;
    pub const RING_GPU_BASE: usize = 0x75d_f138;
    pub const RING_ADDRESS_BASE: usize = 0x75d_f140;
    pub const RING_BASE: usize = 0x75d_f1b8;
    pub const DEFAULT_VIEWS: usize = 0x75e_7540;
    pub const PLACING_DEVICE: usize = 0x75d_f048;
    pub const REMAP_BASE: usize = 0x9e1_dac0;
    pub const REMAP_LEN: usize = 0x9e1_dac8;
    pub const REMAP_TO: usize = 0x9e1_dad0;
    pub const BUFFER_SAMPLES: usize = 0x615_c080;
    pub const FORMAT_BITS: usize = 0x61e_d5b8;
    pub const FORMAT_LAYOUTS: usize = 0x61e_db9c;
    pub const RESOURCE_IID: usize = 0x63f_a690;
    pub const POOL_COUNT: usize = 0xa94_3ab8;
}

/// Fields of a context that the graphics and the compute layout keep at the same offset.
pub mod ctx_field {
    pub const DIRTY: usize = 0x20;
    pub const CBV_TABLE: usize = 0x5540;
    pub const CBV_RECORDS: usize = 0x7440;
    pub const KEPT_CBV: usize = 0xdb40;
    pub const CBV_DIRTY: u64 = 0x1000;
    pub const SRV_TABLE: usize = 0x40;
    pub const UAV_TABLE: usize = 0x39c0;
    pub const KEPT_SRV: usize = 0xe800;
    pub const SRV_DIRTY: u64 = 1;
    pub const UAV_DIRTY: u64 = 0x10;
}

/// The view slot records of a command buffer, at the same offset in both context layouts.
pub mod view_slot {
    pub const SRV_RECORDS: usize = 0x1_fa20;
    pub const UAV_RECORDS: usize = 0x2_e020;
    pub const SIZE: usize = 0x20;
    pub const HANDLE: usize = 0x18;
}

/// Fields of a buffer object and of the parameters it is created from.
pub mod buffer_field {
    pub const ELEMENTS: usize = 0x8;
    pub const STRIDE: usize = 0xc;
    pub const STRIDE_BITS: u16 = 0xfff;
    pub const USAGE: usize = 0xe;
    pub const USAGE_PADDED: u16 = 7;
    pub const USAGE_VIEWED: u16 = 4;
    pub const USAGE_PLACED_ALONE: u16 = 0x100;
    pub const USAGE_PLACED: u16 = 0x200;
    pub const POOL: usize = 0x10;
    pub const POOL_OWNS_BYTES: u8 = 4;
    pub const POOL_INDEX: usize = 0x12;
    pub const ADDRESS: usize = 0x18;
    pub const RESOURCE: usize = 0x20;
    pub const VIEW: usize = 0x38;
    pub const INIT_DATA: usize = 0;
    pub const INIT_DATA_LEN: usize = 8;
    pub const INIT_ADDRESS: usize = 0x10;
    pub const ALIGNMENT: u32 = 0x10;
}

/// Fields of a constant-buffer slot record this batch rewrites besides those `sga_step4` names.
pub mod cbv_slot {
    pub const COUNT: usize = 0x8;
    pub const OFFSET: usize = 0x14;
    pub const RING_ALIGNMENT: u32 = 0x10;
}

/// Fields of the device object.
pub mod device_field {
    pub const WRITES_VIEWS_ITSELF: usize = 0x18;
}

/// Fields of a texture object.
pub mod texture_field {
    pub const PLACED_SIZE: usize = 0x8;
    pub const RESOURCE: usize = 0x20;
    pub const VIEW_RECORD: usize = 0x28;
    pub const ARRAY_SIZE: usize = 0x3c;
    pub const KIND: usize = 0x3e;
    pub const FORMAT: usize = 0x3f;
    pub const MULTISAMPLED: usize = 0x41;
    pub const KIND_3D: u8 = 3;
}

/// Fields of a render-target or depth view object and of the parameters it is created from.
pub mod target_view {
    pub const TEXTURE: usize = 0x8;
    pub const HANDLE: usize = 0x20;
    pub const PARAM_FORMAT: usize = 0xc;
    pub const PARAM_DEPTH_FLAGS: usize = 0x10;
    pub const PARAM_STENCIL_FLAG: usize = 0x11;
}

/// Fields of a texture's view record.
pub mod view_record {
    pub const HANDLE: usize = 0x18;
    pub const WORDS: usize = 4;
}

const INLINE_VIEW_TAG: u64 = 0x10_0000_0000_0000;
const INLINE_VIEW_SIZE_TAG: u64 = 0x2_403c_0000_0000;
const FORMAT_D32_FLOAT_S8X24: u8 = 0x14;
const FORMAT_D24_UNORM_S8: u8 = 0x76;
const FORMAT_RAW: u8 = 0x27;
const BUFFER_DIMENSION: u64 = 1;
const BUFFER_SHAPE: u64 = 0x1_0001_0000_0001;
const BUFFER_UNORDERED: u32 = 0x2_0004;
const SHADER_MAPPING: u64 = 0x1688;
const STATE_UNSET: u32 = 0xffff_ffff;

/// Where the globals this batch reads live in the mapped image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Addresses {
    pub device: usize,
    pub sampler_distance: usize,
    pub ring_gpu_base: usize,
    pub ring_address_base: usize,
    pub ring_base: usize,
    pub default_views: usize,
    pub placing_device: usize,
    pub remap_base: usize,
    pub remap_len: usize,
    pub remap_to: usize,
    pub buffer_samples: usize,
    pub format_bits: usize,
    pub format_layouts: usize,
    pub resource_iid: usize,
    pub pool_count: usize,
}

impl Addresses {
    pub const fn from_image(base: usize) -> Self {
        Self {
            device: base + title_rva::DEVICE,
            sampler_distance: base + title_rva::SAMPLER_DISTANCE,
            ring_gpu_base: base + title_rva::RING_GPU_BASE,
            ring_address_base: base + title_rva::RING_ADDRESS_BASE,
            ring_base: base + title_rva::RING_BASE,
            default_views: base + title_rva::DEFAULT_VIEWS,
            placing_device: base + title_rva::PLACING_DEVICE,
            remap_base: base + title_rva::REMAP_BASE,
            remap_len: base + title_rva::REMAP_LEN,
            remap_to: base + title_rva::REMAP_TO,
            buffer_samples: base + title_rva::BUFFER_SAMPLES,
            format_bits: base + title_rva::FORMAT_BITS,
            format_layouts: base + title_rva::FORMAT_LAYOUTS,
            resource_iid: base + title_rva::RESOURCE_IID,
            pool_count: base + title_rva::POOL_COUNT,
        }
    }
}

/// One device call an entry makes, with the descriptions the title builds on its stack held by value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceCmd {
    ConstantBufferView {
        location: u64,
        size: u32,
        handle: u64,
    },
    ShaderResourceView {
        resource: u64,
        desc: u64,
        handle: u64,
    },
    UnorderedAccessView {
        resource: u64,
        counter: u64,
        desc: u64,
        handle: u64,
    },
    RenderTargetView {
        resource: u64,
        desc: [u64; 3],
        handle: u64,
    },
    DepthStencilView {
        resource: u64,
        desc: [u64; 3],
        handle: u64,
    },
    CopyDescriptors {
        count: u32,
        to: u64,
        from: u64,
        kind: u32,
    },
    Sampler {
        desc: u64,
        handle: u64,
    },
    PlacedView {
        unordered: bool,
        resource: [u64; 7],
        view: [u64; 8],
        handle: u64,
    },
    PlacedViewAt {
        resource: u64,
        view: u64,
        handle: u64,
    },
    PlacedResource {
        address: u64,
        desc: [u64; 8],
        state: u32,
        clear: u64,
        iid: u64,
        out: u64,
    },
}

#[repr(C)]
struct ConstantBufferViewDesc {
    location: u64,
    size: u32,
    unused: u32,
}

fn words<const N: usize>(memory: &dyn Memory, location: u64) -> [u64; N] {
    let mut read = [0; N];
    if location != 0 {
        for (index, data_word) in read.iter_mut().enumerate() {
            *data_word = memory.u64(location as usize + 8 * index);
        }
    }
    read
}

fn low_halves<const N: usize>(mut data_words: [u64; N], padded: &[usize]) -> [u64; N] {
    for data_word in padded {
        data_words[*data_word] &= u32::MAX as u64;
    }
    data_words
}

fn list(fields: &mut Fields, name: &'static str, data_words: &[u64]) {
    fields.extend(
        data_words
            .iter()
            .enumerate()
            .map(|(element, data_word)| (name, element as u32, *data_word)),
    );
}

impl DeviceCmd {
    /// The command a call through a tapped device slot makes.
    pub fn from_call(call: &DeviceCall, memory: &dyn Memory) -> Option<Self> {
        let [left, right, c, d, e, f] = call.args;
        let positioned = |unordered, padded: &[usize]| Self::PlacedView {
            unordered,
            resource: low_halves(words(memory, left), &[0, 6]),
            view: low_halves(words(memory, right), padded),
            handle: c,
        };
        Some(match call.slot {
            device_slot::CONSTANT_BUFFER_VIEW => {
                let [location, size] = words(memory, left);
                Self::ConstantBufferView {
                    location,
                    size: size as u32,
                    handle: right,
                }
            }
            device_slot::SHADER_RESOURCE_VIEW => Self::ShaderResourceView {
                resource: left,
                desc: right,
                handle: c,
            },
            device_slot::UNORDERED_ACCESS_VIEW => Self::UnorderedAccessView {
                resource: left,
                counter: right,
                desc: c,
                handle: d,
            },
            device_slot::RENDER_TARGET_VIEW => Self::RenderTargetView {
                resource: left,
                desc: words(memory, right),
                handle: c,
            },
            device_slot::DEPTH_STENCIL_VIEW => Self::DepthStencilView {
                resource: left,
                desc: words(memory, right),
                handle: c,
            },
            device_slot::COPY_DESCRIPTORS => Self::CopyDescriptors {
                count: left as u32,
                to: right,
                from: c,
                kind: d as u32,
            },
            device_slot::SAMPLER => Self::Sampler {
                desc: left,
                handle: right,
            },
            device_slot::PLACED_SHADER_RESOURCE_VIEW => positioned(false, &[1, 4]),
            device_slot::PLACED_UNORDERED_ACCESS_VIEW => positioned(true, &[4, 7]),
            device_slot::PLACED_RESOURCE => Self::PlacedResource {
                address: left,
                desc: low_halves(words(memory, right), &[0]),
                state: c as u32,
                clear: d,
                iid: e,
                out: f,
            },
            _ => return None,
        })
    }

    /// The command of a call, with a placed view's descriptions left where its caller keeps them.
    pub fn passed(call: &DeviceCall, memory: &dyn Memory) -> Option<Self> {
        let [resource, resource_view, raw_handle, ..] = call.args;
        match call.slot {
            device_slot::PLACED_SHADER_RESOURCE_VIEW => Some(Self::PlacedViewAt {
                resource,
                view: resource_view,
                handle: raw_handle,
            }),
            _ => Self::from_call(call, memory),
        }
    }

    /// The device slot the command goes through.
    pub const fn slot(&self) -> usize {
        match self {
            Self::ConstantBufferView { .. } => device_slot::CONSTANT_BUFFER_VIEW,
            Self::ShaderResourceView { .. } => device_slot::SHADER_RESOURCE_VIEW,
            Self::UnorderedAccessView { .. } => device_slot::UNORDERED_ACCESS_VIEW,
            Self::RenderTargetView { .. } => device_slot::RENDER_TARGET_VIEW,
            Self::DepthStencilView { .. } => device_slot::DEPTH_STENCIL_VIEW,
            Self::CopyDescriptors { .. } => device_slot::COPY_DESCRIPTORS,
            Self::Sampler { .. } => device_slot::SAMPLER,
            Self::PlacedView {
                unordered: false, ..
            }
            | Self::PlacedViewAt { .. } => device_slot::PLACED_SHADER_RESOURCE_VIEW,
            Self::PlacedView {
                unordered: true, ..
            } => device_slot::PLACED_UNORDERED_ACCESS_VIEW,
            Self::PlacedResource { .. } => device_slot::PLACED_RESOURCE,
        }
    }

    pub(crate) fn fields(&self) -> Named {
        let described = |name, resource: u64, descriptor: &[u64; 3], raw_handle: u64| {
            let mut fields = scalars([("resource", resource), ("handle", raw_handle)]);
            list(&mut fields, "desc", descriptor);
            (name, fields)
        };
        match self {
            Self::ConstantBufferView {
                location,
                size,
                handle: raw_handle,
            } => (
                "ConstantBufferView",
                scalars([
                    ("location", *location),
                    ("size", *size as u64),
                    ("handle", *raw_handle),
                ]),
            ),
            Self::ShaderResourceView {
                resource,
                desc: descriptor,
                handle: raw_handle,
            } => (
                "ShaderResourceView",
                scalars([
                    ("resource", *resource),
                    ("desc", *descriptor),
                    ("handle", *raw_handle),
                ]),
            ),
            Self::UnorderedAccessView {
                resource,
                counter,
                desc: descriptor,
                handle: raw_handle,
            } => (
                "UnorderedAccessView",
                scalars([
                    ("resource", *resource),
                    ("counter", *counter),
                    ("desc", *descriptor),
                    ("handle", *raw_handle),
                ]),
            ),
            Self::RenderTargetView {
                resource,
                desc: descriptor,
                handle: raw_handle,
            } => described("RenderTargetView", *resource, descriptor, *raw_handle),
            Self::DepthStencilView {
                resource,
                desc: descriptor,
                handle: raw_handle,
            } => described("DepthStencilView", *resource, descriptor, *raw_handle),
            Self::CopyDescriptors {
                count: total,
                to: destination,
                from: origin,
                kind: category,
            } => (
                "CopyDescriptors",
                scalars([
                    ("count", *total as u64),
                    ("to", *destination),
                    ("from", *origin),
                    ("kind", *category as u64),
                ]),
            ),
            Self::Sampler {
                desc: descriptor,
                handle: raw_handle,
            } => (
                "Sampler",
                scalars([("desc", *descriptor), ("handle", *raw_handle)]),
            ),
            Self::PlacedView {
                unordered,
                resource,
                view: resource_view,
                handle: raw_handle,
            } => {
                let mut fields = scalars([("handle", *raw_handle)]);
                list(&mut fields, "resource", resource);
                list(&mut fields, "view", resource_view);
                (
                    if *unordered {
                        "PlacedUnorderedAccessView"
                    } else {
                        "PlacedShaderResourceView"
                    },
                    fields,
                )
            }
            Self::PlacedViewAt {
                resource,
                view: resource_view,
                handle: raw_handle,
            } => (
                "PlacedShaderResourceView",
                scalars([
                    ("resource", *resource),
                    ("view", *resource_view),
                    ("handle", *raw_handle),
                ]),
            ),
            Self::PlacedResource {
                address,
                desc: descriptor,
                state: current_state,
                clear,
                iid: interface_id,
                out: output,
            } => {
                let mut fields = scalars([
                    ("address", *address),
                    ("state", *current_state as u64),
                    ("clear", *clear),
                    ("iid", *interface_id),
                    ("out", *output),
                ]);
                list(&mut fields, "desc", descriptor);
                ("PlacedResource", fields)
            }
        }
    }

    unsafe fn send(&self, bridge: &Step4bBridge, device: *mut c_void) -> i32 {
        let object = |address: u64| address as *mut c_void;
        let described = |descriptor: &[u64; 3]| descriptor.as_ptr().cast::<c_void>();
        unsafe {
            match self {
                Self::ConstantBufferView {
                    location,
                    size,
                    handle: raw_handle,
                } => {
                    let descriptor = ConstantBufferViewDesc {
                        location: *location,
                        size: *size,
                        unused: 0,
                    };
                    (bridge.constant_buffer_view)(
                        device,
                        (&raw const descriptor).cast(),
                        *raw_handle,
                    );
                }
                Self::ShaderResourceView {
                    resource,
                    desc: descriptor,
                    handle: raw_handle,
                } => {
                    (bridge.shader_resource_view)(
                        device,
                        object(*resource),
                        object(*descriptor),
                        *raw_handle,
                    );
                }
                Self::UnorderedAccessView {
                    resource,
                    counter,
                    desc: descriptor,
                    handle: raw_handle,
                } => {
                    (bridge.unordered_access_view)(
                        device,
                        object(*resource),
                        object(*counter),
                        object(*descriptor),
                        *raw_handle,
                    );
                }
                Self::RenderTargetView {
                    resource,
                    desc: descriptor,
                    handle: raw_handle,
                } => {
                    (bridge.render_target_view)(
                        device,
                        object(*resource),
                        described(descriptor),
                        *raw_handle,
                    );
                }
                Self::DepthStencilView {
                    resource,
                    desc: descriptor,
                    handle: raw_handle,
                } => {
                    (bridge.depth_stencil_view)(
                        device,
                        object(*resource),
                        described(descriptor),
                        *raw_handle,
                    );
                }
                Self::CopyDescriptors {
                    count: total,
                    to: destination,
                    from: origin,
                    kind: category,
                } => (bridge.copy_descriptors)(device, *total, *destination, *origin, *category),
                Self::Sampler {
                    desc: descriptor,
                    handle: raw_handle,
                } => (bridge.sampler)(device, object(*descriptor), *raw_handle),
                Self::PlacedView {
                    unordered: false,
                    resource,
                    view: resource_view,
                    handle: raw_handle,
                } => {
                    (bridge.placed_shader_resource_view)(
                        device,
                        resource.as_ptr().cast(),
                        resource_view.as_ptr().cast(),
                        *raw_handle,
                    );
                }
                Self::PlacedView {
                    unordered: true,
                    resource,
                    view: resource_view,
                    handle: raw_handle,
                } => {
                    (bridge.placed_unordered_access_view)(
                        device,
                        resource.as_ptr().cast(),
                        resource_view.as_ptr().cast(),
                        *raw_handle,
                    );
                }
                Self::PlacedViewAt {
                    resource,
                    view: resource_view,
                    handle: raw_handle,
                } => {
                    (bridge.placed_shader_resource_view)(
                        device,
                        object(*resource),
                        object(*resource_view),
                        *raw_handle,
                    );
                }
                Self::PlacedResource {
                    address,
                    desc: descriptor,
                    state: current_state,
                    clear,
                    iid: interface_id,
                    out: output,
                } => {
                    let output = *output as *mut *mut c_void;
                    return (bridge.placed_resource)(
                        device,
                        *address,
                        descriptor.as_ptr().cast(),
                        *current_state,
                        object(*clear),
                        object(*interface_id),
                        output,
                    );
                }
            }
        }
        0
    }
}

/// Decodes a tapped device call into the named fields the live comparison lines up.
pub(crate) fn decode(call: &DeviceCall, memory: &dyn Memory) -> Named {
    DeviceCmd::from_call(call, memory).map_or(
        ("Unknown", scalars([("slot", call.slot as u64)])),
        |command| command.fields(),
    )
}

fn decode_passed(call: &DeviceCall, memory: &dyn Memory) -> Named {
    DeviceCmd::passed(call, memory).map_or(
        ("Unknown", scalars([("slot", call.slot as u64)])),
        |command| command.fields(),
    )
}

/// The host's device entry points for this batch; `apps/velo` fills it from `velo_gpu::sga_bridge`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Step4bBridge {
    pub constant_buffer_view: unsafe extern "system" fn(*mut c_void, *const c_void, u64),
    pub shader_resource_view:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64),
    pub unordered_access_view:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *const c_void, u64),
    pub render_target_view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64),
    pub depth_stencil_view: unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, u64),
    pub copy_descriptors: unsafe extern "system" fn(*mut c_void, u32, u64, u64, u32),
    pub sampler: unsafe extern "system" fn(*mut c_void, *const c_void, u64),
    pub placed_shader_resource_view:
        unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void, u64),
    pub placed_unordered_access_view:
        unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void, u64),
    pub placed_resource: unsafe extern "system" fn(
        *mut c_void,
        u64,
        *const c_void,
        u32,
        *const c_void,
        *const c_void,
        *mut *mut c_void,
    ) -> i32,
}

pub type HandleFn = unsafe extern "win64" fn(*mut u64);
pub type RingTakeFn = unsafe extern "win64" fn(*mut u8, u32, u32) -> *mut u8;
pub type KeepSlotFn = unsafe extern "win64" fn(*mut u8, u64, *mut u8, u32);
pub type ViewFromInfoFn = unsafe extern "win64" fn(*mut u8, u32, u32) -> u64;
pub type BufferTakeFn = unsafe extern "win64" fn(u32, u32, u32, u32) -> *mut u8;
pub type BufferGiveBackFn = unsafe extern "win64" fn(u32, *mut u8);
pub type CheckResultFn = unsafe extern "win64" fn(i32);

/// The title functions the native bodies still call.
#[derive(Clone, Copy)]
pub struct Step4bTitle {
    pub rtv_handle: HandleFn,
    pub dsv_handle: HandleFn,
    pub gfx_ring_take: RingTakeFn,
    pub compute_ring_take: RingTakeFn,
    pub gfx_keep_cbv: KeepSlotFn,
    pub compute_keep_cbv: KeepSlotFn,
    pub view_from_info: ViewFromInfoFn,
    pub gfx_keep_srv: KeepSlotFn,
    pub compute_keep_srv: KeepSlotFn,
    pub buffer_take: BufferTakeFn,
    pub buffer_give_back: BufferGiveBackFn,
    pub check_result: CheckResultFn,
    pub view_handle: HandleFn,
}

impl Step4bTitle {
    /// # Safety
    /// `base` must be the mapped image of the title build the Step 4B targets were cut from.
    pub unsafe fn from_image(base: usize) -> Self {
        unsafe fn at<F: Copy>(address: usize) -> F {
            const { assert!(size_of::<F>() == size_of::<usize>()) };
            unsafe { mem::transmute_copy::<usize, F>(&address) }
        }
        unsafe {
            Self {
                rtv_handle: at(base + title_rva::RTV_HANDLE),
                dsv_handle: at(base + title_rva::DSV_HANDLE),
                gfx_ring_take: at(base + title_rva::GFX_RING_TAKE),
                compute_ring_take: at(base + title_rva::COMPUTE_RING_TAKE),
                gfx_keep_cbv: at(base + title_rva::GFX_KEEP_CBV),
                compute_keep_cbv: at(base + title_rva::COMPUTE_KEEP_CBV),
                view_from_info: at(base + title_rva::VIEW_FROM_INFO),
                gfx_keep_srv: at(base + title_rva::GFX_KEEP_SRV),
                compute_keep_srv: at(base + title_rva::COMPUTE_KEEP_SRV),
                buffer_take: at(base + title_rva::BUFFER_TAKE),
                buffer_give_back: at(base + title_rva::BUFFER_GIVE_BACK),
                check_result: at(base + title_rva::CHECK_RESULT),
                view_handle: at(base + title_rva::VIEW_HANDLE),
            }
        }
    }
}

/// What a title entry of this batch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step4bKind {
    ShaderResourceView,
    UnorderedAccessView,
    Sampler,
    Publish,
    RenderTargetView,
    DepthStencilView,
    CbvAt(ContextClass),
    CbvAtRingAddress(ContextClass),
    CbvFromData(ContextClass),
    TextureDefaultView,
    PlacedSrv,
    SrvBufferAt(ContextClass),
    UavBufferAt(ContextClass),
    SrvFromData(ContextClass),
    BufferCreate,
}

impl Step4bKind {
    /// The device slots the entry calls itself; those its callees call belong to their own entries.
    pub const fn slots(self) -> &'static [usize] {
        match self {
            Self::ShaderResourceView => &[device_slot::SHADER_RESOURCE_VIEW],
            Self::UnorderedAccessView => &[device_slot::UNORDERED_ACCESS_VIEW],
            Self::Sampler => &[device_slot::SAMPLER],
            Self::Publish | Self::TextureDefaultView => &[device_slot::COPY_DESCRIPTORS],
            Self::RenderTargetView => &[device_slot::RENDER_TARGET_VIEW],
            Self::DepthStencilView => &[device_slot::DEPTH_STENCIL_VIEW],
            Self::CbvAt(_) | Self::CbvFromData(_) => &[device_slot::CONSTANT_BUFFER_VIEW],
            Self::CbvAtRingAddress(_) => &[],
            Self::PlacedSrv | Self::SrvBufferAt(_) | Self::SrvFromData(_) => {
                &[device_slot::PLACED_SHADER_RESOURCE_VIEW]
            }
            Self::UavBufferAt(_) => &[device_slot::PLACED_UNORDERED_ACCESS_VIEW],
            Self::BufferCreate => &[
                device_slot::PLACED_RESOURCE,
                device_slot::CONSTANT_BUFFER_VIEW,
            ],
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::ShaderResourceView => "ShaderResourceViewCreate",
            Self::UnorderedAccessView => "UnorderedAccessViewCreate",
            Self::Sampler => "SamplerCreate",
            Self::Publish => "PublishRecord",
            Self::RenderTargetView => "RenderTargetViewCreate",
            Self::DepthStencilView => "DepthStencilViewCreate",
            Self::CbvAt(_) => "CbvSlotAt",
            Self::CbvAtRingAddress(_) => "CbvSlotAtRingAddress",
            Self::CbvFromData(_) => "CbvSlotFromData",
            Self::TextureDefaultView => "TextureDefaultView",
            Self::PlacedSrv => "PlacedSrvCreate",
            Self::SrvBufferAt(_) => "SrvSlotBufferAt",
            Self::UavBufferAt(_) => "UavSlotBufferAt",
            Self::SrvFromData(_) => "SrvSlotFromData",
            Self::BufferCreate => "BufferCreate",
        }
    }

    pub(crate) fn decoder(self) -> Decode {
        match self {
            Self::PlacedSrv => decode_passed,
            _ => decode,
        }
    }

    /// The part of the returned register the entry sets.
    pub const fn returned(self, raw_value: u64) -> u64 {
        match self {
            Self::BufferCreate => raw_value & 0xff,
            _ => raw_value,
        }
    }
}

/// One store an entry makes: `bytes` bytes of `value` at `at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Write {
    pub name: &'static str,
    pub element: u32,
    pub at: usize,
    pub bytes: u8,
    pub value: u64,
}

impl Write {
    fn read(&self, memory: &dyn Memory) -> u64 {
        match self.bytes {
            1 => memory.u8(self.at) as u64,
            2 => memory.u16(self.at) as u64,
            4 => memory.u32(self.at) as u64,
            _ => memory.u64(self.at),
        }
    }

    unsafe fn apply(&self) {
        let location = self.at as *mut u8;
        unsafe {
            match self.bytes {
                1 => store(location, 0, self.value as u8),
                2 => store(location, 0, self.value as u16),
                4 => store(location, 0, self.value as u32),
                _ => store(location, 0, self.value),
            }
        }
    }
}

const MAX_WRITES: usize = 8;

/// What one entry does itself: its device calls in order, its stores and the value it returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Effects {
    pub calls: [Option<DeviceCmd>; 2],
    pub writes: [Option<Write>; MAX_WRITES],
    pub result: Option<u64>,
}

impl Effects {
    fn write_element(
        &mut self,
        name: &'static str,
        element: u32,
        location: usize,
        raw_bytes: u8,
        value: u64,
    ) {
        if let Some(free) = self.writes.iter_mut().find(|write| write.is_none()) {
            *free = Some(Write {
                name,
                element,
                at: location,
                bytes: raw_bytes,
                value,
            });
        }
    }

    fn write(&mut self, name: &'static str, location: usize, raw_bytes: u8, value: u64) {
        self.write_element(name, 0, location, raw_bytes, value);
    }

    fn call(&mut self, command: DeviceCmd) {
        if let Some(free) = self.calls.iter_mut().find(|call| call.is_none()) {
            *free = Some(command);
        }
    }

    /// The device calls of the entry that go through one of `slots`, as the live comparison names them.
    pub(crate) fn calls_through(&self, slots: &[usize]) -> Vec<Named> {
        self.calls
            .iter()
            .flatten()
            .filter(|command| slots.contains(&command.slot()))
            .map(DeviceCmd::fields)
            .collect()
    }

    /// The stores and the result the title body left differently.
    pub(crate) fn drift(&self, memory: &dyn Memory, name: &'static str, result: u64) -> Vec<Drift> {
        let mut native = Fields::new();
        let mut xbox = Fields::new();
        for write in self.writes.iter().flatten() {
            native.push((write.name, write.element, write.value));
            xbox.push((write.name, write.element, write.read(memory)));
        }
        if let Some(value) = self.result {
            native.push(("result", 0, value));
            xbox.push(("result", 0, result));
        }
        compare_all(vec![(name, native)], vec![(name, xbox)])
            .err()
            .unwrap_or_default()
    }
}

/// The words an entry both reads and rewrites, as they were when it was entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Before {
    pub header: u32,
    pub dirty: u64,
    pub pool: u8,
}

fn context_of(category: Step4bKind, arguments: [u64; 6]) -> Option<usize> {
    match category {
        Step4bKind::CbvAt(class)
        | Step4bKind::CbvAtRingAddress(class)
        | Step4bKind::CbvFromData(class)
        | Step4bKind::SrvBufferAt(class)
        | Step4bKind::UavBufferAt(class)
        | Step4bKind::SrvFromData(class) => {
            Some((arguments[0] as usize).wrapping_sub(class.command_buffer()))
        }
        _ => None,
    }
}

struct CbvSlot {
    context: usize,
    index: usize,
}

impl CbvSlot {
    fn of(category: Step4bKind, arguments: [u64; 6]) -> Option<Self> {
        let index = match category {
            Step4bKind::CbvAt(_) | Step4bKind::CbvAtRingAddress(_) => {
                (arguments[1] as u16 >> 2) as usize
            }
            Step4bKind::CbvFromData(_) => arguments[1] as usize,
            _ => return None,
        };
        Some(Self {
            context: context_of(category, arguments)?,
            index,
        })
    }

    fn record(&self) -> usize {
        self.context
            .wrapping_add(ctx_field::CBV_RECORDS)
            .wrapping_add(self.index.wrapping_mul(cbv_record::SIZE))
    }

    fn kept(&self) -> usize {
        self.context
            .wrapping_add(ctx_field::KEPT_CBV)
            .wrapping_add(self.index.wrapping_mul(8))
    }

    fn table_entry(&self) -> usize {
        self.context
            .wrapping_add(ctx_field::CBV_TABLE)
            .wrapping_add(self.index.wrapping_mul(8))
    }
}

/// Reads what `effects` needs of the state the entry is about to rewrite.
pub(crate) fn snapshot(memory: &dyn Memory, category: Step4bKind, arguments: [u64; 6]) -> Before {
    let header = CbvSlot::of(category, arguments)
        .map_or(0, |slot| memory.u32(slot.record() + cbv_record::HEADER));
    let is_dirty =
        context_of(category, arguments).map_or(0, |context| memory.u64(context + ctx_field::DIRTY));
    let pool = if category == Step4bKind::BufferCreate {
        memory.u8(arguments[0] as usize + buffer_field::POOL)
    } else {
        0
    };
    Before {
        header,
        dirty: is_dirty,
        pool,
    }
}

fn device_writes_views_itself(memory: &dyn Memory, addresses: &Addresses) -> bool {
    memory.u8(memory.u64(addresses.device) as usize + device_field::WRITES_VIEWS_ITSELF) != 0
}

#[derive(Default)]
struct ViewDesc([u8; 24]);

impl ViewDesc {
    fn u32(&mut self, location: usize, value: u32) {
        self.0[location..location + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, location: usize, value: u64) {
        self.0[location..location + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn words(&self) -> [u64; 3] {
        array::from_fn(|data_word| {
            u64::from_le_bytes(array::from_fn(|byte| self.0[8 * data_word + byte]))
        })
    }
}

fn render_target_desc(memory: &dyn Memory, texture: usize, parameters: usize) -> [u64; 3] {
    const DIMENSION: usize = 4;
    const FIRST: usize = 8;
    const LAST: usize = 0x10;
    let mut descriptor = ViewDesc::default();
    let requested = memory.u8(parameters + target_view::PARAM_FORMAT);
    let format = if requested == 0 {
        memory.u8(texture + texture_field::FORMAT)
    } else {
        requested
    };
    descriptor.u32(0, format as u32);
    let multisampled = memory.u8(texture + texture_field::MULTISAMPLED) != 0;
    let layered = memory.u16(texture + texture_field::ARRAY_SIZE) >= 2;
    let sliced = |descriptor: &mut ViewDesc, dimension| {
        descriptor.u32(DIMENSION, dimension);
        descriptor.u64(FIRST, memory.u64(parameters));
        descriptor.u32(LAST, memory.u32(parameters + 8));
    };
    match (
        memory.u8(texture + texture_field::KIND),
        multisampled,
        layered,
    ) {
        (1 | 2, false, false) => {
            descriptor.u32(DIMENSION, 4);
            descriptor.u32(FIRST, memory.u32(parameters));
        }
        (1 | 2, false, true) => sliced(&mut descriptor, 5),
        (1 | 2, true, false) => descriptor.u32(DIMENSION, 6),
        (1 | 2, true, true) => {
            descriptor.u32(DIMENSION, 7);
            descriptor.u64(FIRST, memory.u64(parameters + 4));
        }
        (texture_field::KIND_3D, ..) => sliced(&mut descriptor, 8),
        (0, ..) => descriptor.u32(DIMENSION, 2),
        _ => {}
    }
    descriptor.words()
}

fn depth_stencil_desc(memory: &dyn Memory, texture: usize, parameters: usize) -> [u64; 3] {
    const DIMENSION: usize = 4;
    const FLAGS: usize = 8;
    const FIRST: usize = 0xc;
    const LAST: usize = 0x14;
    let mut descriptor = ViewDesc::default();
    let format = memory.u8(texture + texture_field::FORMAT);
    let has_stencil = matches!(format, FORMAT_D24_UNORM_S8 | FORMAT_D32_FLOAT_S8X24) as u8;
    let stencil_flag = has_stencil & memory.u8(parameters + target_view::PARAM_STENCIL_FLAG);
    descriptor.u32(0, format as u32);
    descriptor.u32(
        FLAGS,
        memory.u8(parameters + target_view::PARAM_DEPTH_FLAGS) as u32 + 2 * stencil_flag as u32,
    );
    let multisampled = memory.u8(texture + texture_field::MULTISAMPLED) != 0;
    let layered = memory.u8(texture + texture_field::KIND) != texture_field::KIND_3D
        && memory.u16(texture + texture_field::ARRAY_SIZE) >= 2;
    match (multisampled, layered) {
        (false, false) => {
            descriptor.u32(DIMENSION, 3);
            descriptor.u32(FIRST, memory.u32(parameters));
        }
        (false, true) => {
            descriptor.u32(DIMENSION, 4);
            descriptor.u64(FIRST, memory.u64(parameters));
            descriptor.u32(LAST, memory.u32(parameters + 8));
        }
        (true, false) => descriptor.u32(DIMENSION, 5),
        (true, true) => {
            descriptor.u32(DIMENSION, 6);
            descriptor.u64(FIRST, memory.u64(parameters + 4));
        }
    }
    descriptor.words()
}

struct Rewrite {
    base: u64,
    offset: u64,
    size: u64,
}

fn rewrite_cbv(
    memory: &dyn Memory,
    addresses: &Addresses,
    effects: &mut Effects,
    earlier: &Before,
    slot: &CbvSlot,
    rewrite: Rewrite,
) -> usize {
    let record = slot.record();
    let header = (earlier.header & cbv_record::HEADER_KEPT) | cbv_record::HEADER_RING;
    effects.write(
        "count",
        record + cbv_slot::COUNT,
        4,
        (rewrite.size >> 4) as u32 as u64,
    );
    effects.write(
        "header",
        record + cbv_record::HEADER,
        2,
        header as u16 as u64,
    );
    effects.write(
        "offset",
        record + cbv_slot::OFFSET,
        4,
        rewrite.offset as u32 as u64,
    );
    effects.write("resource", record + cbv_record::RESOURCE, 8, 0);
    let location = rewrite.base.wrapping_add(rewrite.offset);
    let rounded = (rewrite.size as u32).wrapping_add(0xf);
    let raw_handle = memory.u64(record + cbv_record::HANDLE);
    if device_writes_views_itself(memory, addresses) {
        effects.call(DeviceCmd::ConstantBufferView {
            location,
            size: rounded & !0xf,
            handle: raw_handle,
        });
    } else {
        effects.write(
            "view",
            raw_handle as usize,
            8,
            location.wrapping_add(INLINE_VIEW_TAG),
        );
        effects.write(
            "view_size",
            raw_handle as usize + 8,
            8,
            INLINE_VIEW_SIZE_TAG | (rounded >> 4) as u64,
        );
    }
    record
}

fn translated(memory: &dyn Memory, addresses: &Addresses, address: u64) -> u64 {
    let base = memory.u64(addresses.remap_base);
    if base <= address && address < base.wrapping_add(memory.u64(addresses.remap_len)) {
        address
            .wrapping_sub(base)
            .wrapping_add(memory.u64(addresses.remap_to))
    } else {
        address
    }
}

fn format_entry(memory: &dyn Memory, table: usize, format: u8) -> u32 {
    if format as i8 <= 0 {
        0
    } else {
        memory.u32(table + 4 * (format as usize - 1))
    }
}

fn buffer_resource(
    memory: &dyn Memory,
    addresses: &Addresses,
    width: u64,
    flag_bits: u32,
) -> [u64; 7] {
    let samples = memory.u64(addresses.buffer_samples);
    [
        1,
        0,
        width,
        BUFFER_SHAPE,
        samples,
        samples,
        flag_bits as u64,
    ]
}

struct BufferView {
    format: u8,
    address: u64,
    size: u64,
    stride: u64,
}

impl BufferView {
    fn head(&self) -> u64 {
        self.format as u64 | BUFFER_DIMENSION << 32
    }

    fn counted(&self, each: u64) -> u64 {
        let elements = if each == 0 {
            1
        } else {
            (self.size / each) as u32
        };
        elements as u64 | (self.stride as u32 as u64) << 32
    }

    fn raw(&self) -> u64 {
        (self.format == FORMAT_RAW && self.stride == 0) as u64
    }

    fn format_bytes(&self, memory: &dyn Memory, addresses: &Addresses) -> u32 {
        format_entry(memory, addresses.format_bits, self.format) >> 3
    }

    fn shader(&self, memory: &dyn Memory, addresses: &Addresses) -> [u64; 8] {
        let each = if self.stride != 0 {
            self.stride
        } else {
            self.format_bytes(memory, addresses) as u64
        };
        let layout = format_entry(memory, addresses.format_layouts, self.format) as u64;
        [
            self.head(),
            SHADER_MAPPING,
            0,
            self.counted(each),
            self.raw(),
            translated(memory, addresses, self.address),
            layout,
            0,
        ]
    }

    fn unordered(&self, memory: &dyn Memory, addresses: &Addresses) -> [u64; 8] {
        let each = if self.stride != 0 {
            self.stride as u32
        } else {
            self.format_bytes(memory, addresses)
        };
        [
            self.head(),
            0,
            self.counted(each as u64),
            0,
            self.raw(),
            self.address,
            0,
            0,
        ]
    }
}

struct BufferShape {
    bytes: u32,
    padded: u32,
    usage: u16,
}

fn buffer_shape(memory: &dyn Memory, buffer: usize) -> BufferShape {
    let stride = memory.u16(buffer + buffer_field::STRIDE) & buffer_field::STRIDE_BITS;
    let raw_bytes = (stride as u32).wrapping_mul(memory.u32(buffer + buffer_field::ELEMENTS));
    let usage = memory.u16(buffer + buffer_field::USAGE);
    let padded = if usage & buffer_field::USAGE_PADDED != 0 {
        raw_bytes.wrapping_add(0xf) & !0xf
    } else {
        raw_bytes
    };
    BufferShape {
        bytes: raw_bytes,
        padded,
        usage,
    }
}

fn buffer_is_placed(memory: &dyn Memory, addresses: &Addresses, buffer: usize) -> bool {
    if memory
        .u16(buffer + buffer_field::POOL_INDEX)
        .wrapping_sub(1)
        < memory.u16(addresses.pool_count)
    {
        return true;
    }
    let usage = memory.u16(buffer + buffer_field::USAGE);
    let pool = (memory.u8(buffer + buffer_field::POOL) >> 3) & 3;
    (usage == buffer_field::USAGE_PLACED_ALONE || usage & buffer_field::USAGE_PLACED != 0)
        && pool.wrapping_sub(1) < 2
}

fn buffer_given(memory: &dyn Memory, initial: usize) -> u64 {
    if initial == 0 {
        0
    } else {
        memory.u64(initial + buffer_field::INIT_ADDRESS)
    }
}

fn buffer_placement(
    memory: &dyn Memory,
    addresses: &Addresses,
    buffer: usize,
    address: u64,
) -> Option<DeviceCmd> {
    let shape = buffer_shape(memory, buffer);
    let usage = shape.usage as u32;
    let mut descriptor = [0; 8];
    descriptor[..7].copy_from_slice(&buffer_resource(
        memory,
        addresses,
        shape.padded as u64,
        (usage << 13 | usage >> 5) & BUFFER_UNORDERED,
    ));
    buffer_is_placed(memory, addresses, buffer).then_some(DeviceCmd::PlacedResource {
        address: translated(memory, addresses, address),
        desc: descriptor,
        state: STATE_UNSET,
        clear: 0,
        iid: addresses.resource_iid as u64,
        out: (buffer + buffer_field::RESOURCE) as u64,
    })
}

fn buffer_kept(
    memory: &dyn Memory,
    addresses: &Addresses,
    effects: &mut Effects,
    arguments: [u64; 6],
    earlier: &Before,
    address: u64,
) {
    let buffer = arguments[0] as usize;
    let shape = buffer_shape(memory, buffer);
    let owned = if buffer_given(memory, arguments[1] as usize) != 0 {
        0
    } else {
        buffer_field::POOL_OWNS_BYTES
    };
    effects.write(
        "pool",
        buffer + buffer_field::POOL,
        1,
        (earlier.pool | owned) as u64,
    );
    if !buffer_is_placed(memory, addresses, buffer) {
        effects.write("resource", buffer + buffer_field::RESOURCE, 8, 0);
    }
    effects.write("address", buffer + buffer_field::ADDRESS, 8, address);
    let location = translated(memory, addresses, address);
    if shape.usage & buffer_field::USAGE_VIEWED == 0 {
        effects.write("view", buffer + buffer_field::VIEW, 8, location);
        return;
    }
    let raw_handle = memory.u64(buffer + buffer_field::VIEW);
    if device_writes_views_itself(memory, addresses) {
        effects.call(DeviceCmd::ConstantBufferView {
            location,
            size: shape.padded,
            handle: raw_handle,
        });
    } else {
        effects.write(
            "view_location",
            raw_handle as usize,
            8,
            location.wrapping_add(INLINE_VIEW_TAG),
        );
        effects.write(
            "view_size",
            raw_handle as usize + 8,
            8,
            INLINE_VIEW_SIZE_TAG | (shape.padded as u64 + 0xf) >> 4,
        );
    }
}

/// What the entry of `kind` called with `args` does itself, or `None` on the one path left to the
/// title: a texture placed from its info. `bound` is the value the entry gets from a title
/// allocator: the view handle of a target view, the ring bytes of a slot filled from data, the
/// bytes of a buffer.
pub(crate) fn effects(
    memory: &dyn Memory,
    addresses: &Addresses,
    kind: Step4bKind,
    arguments: [u64; 6],
    earlier: &Before,
    bound: u64,
) -> Option<Effects> {
    let [left, right, c, d, e, f] = arguments;
    let mut effects = Effects::default();
    match kind {
        Step4bKind::ShaderResourceView => effects.call(DeviceCmd::ShaderResourceView {
            resource: left,
            desc: right,
            handle: c,
        }),
        Step4bKind::UnorderedAccessView => {
            effects.call(DeviceCmd::UnorderedAccessView {
                resource: left,
                counter: 0,
                desc: right,
                handle: c,
            });
        }
        Step4bKind::Sampler => effects.call(DeviceCmd::Sampler {
            desc: left,
            handle: right,
        }),
        Step4bKind::Publish if right as u32 == 0 => {}
        Step4bKind::Publish => {
            let destination = left.wrapping_add(memory.u64(addresses.sampler_distance));
            effects.call(DeviceCmd::CopyDescriptors {
                count: 1,
                to: destination,
                from: left,
                kind: 1,
            });
        }
        Step4bKind::RenderTargetView | Step4bKind::DepthStencilView => {
            let resource_view = left as usize;
            let texture = memory.u64(resource_view + target_view::TEXTURE) as usize;
            let resource = memory.u64(texture + texture_field::RESOURCE);
            effects.write("handle", resource_view + target_view::HANDLE, 8, bound);
            effects.call(if kind == Step4bKind::RenderTargetView {
                DeviceCmd::RenderTargetView {
                    resource,
                    desc: render_target_desc(memory, texture, right as usize),
                    handle: bound,
                }
            } else {
                DeviceCmd::DepthStencilView {
                    resource,
                    desc: depth_stencil_desc(memory, texture, right as usize),
                    handle: bound,
                }
            });
        }
        Step4bKind::CbvAt(_) | Step4bKind::CbvAtRingAddress(_) => {
            let slot = CbvSlot::of(kind, arguments)?;
            let destination = if matches!(kind, Step4bKind::CbvAt(_)) {
                Rewrite {
                    base: c,
                    offset: d as u32 as u64,
                    size: e,
                }
            } else {
                let base = memory.u64(addresses.ring_address_base);
                Rewrite {
                    base,
                    offset: (c as u32).wrapping_sub(base as u32) as u64,
                    size: d,
                }
            };
            let record = rewrite_cbv(memory, addresses, &mut effects, earlier, &slot, destination);
            effects.write(
                "dirty",
                slot.context + ctx_field::DIRTY,
                8,
                earlier.dirty | (ctx_field::CBV_DIRTY << (right & 3)),
            );
            effects.write("slot", slot.table_entry(), 8, record as u64);
        }
        Step4bKind::CbvFromData(_) => {
            let slot = CbvSlot::of(kind, arguments)?;
            let rewrite = Rewrite {
                base: memory.u64(addresses.ring_gpu_base),
                offset: bound.wrapping_sub(memory.u64(addresses.ring_base)),
                size: d,
            };
            let record = rewrite_cbv(memory, addresses, &mut effects, earlier, &slot, rewrite);
            effects.result = Some(record as u64);
        }
        Step4bKind::TextureDefaultView => {
            let texture = left as usize;
            if memory.u32(texture + texture_field::PLACED_SIZE) != 0 {
                return None;
            }
            let record = memory.u64(texture + texture_field::VIEW_RECORD) as usize;
            let origin = memory.u64(
                addresses.default_views + 8 * memory.u8(texture + texture_field::KIND) as usize,
            );
            let destination = memory.u64(record + view_record::HANDLE);
            if device_writes_views_itself(memory, addresses) {
                effects.call(DeviceCmd::CopyDescriptors {
                    count: 1,
                    to: destination,
                    from: origin,
                    kind: 0,
                });
            } else {
                for data_word in 0..view_record::WORDS {
                    effects.write_element(
                        "view",
                        data_word as u32,
                        destination as usize + 8 * data_word,
                        8,
                        memory.u64(origin as usize + 8 * data_word),
                    );
                }
            }
        }
        Step4bKind::PlacedSrv => effects.call(DeviceCmd::PlacedViewAt {
            resource: left,
            view: right,
            handle: c,
        }),
        Step4bKind::SrvBufferAt(_) | Step4bKind::UavBufferAt(_) => {
            let unordered = matches!(kind, Step4bKind::UavBufferAt(_));
            let (records, table, is_dirty) = if unordered {
                (
                    view_slot::UAV_RECORDS,
                    ctx_field::UAV_TABLE,
                    ctx_field::UAV_DIRTY,
                )
            } else {
                (
                    view_slot::SRV_RECORDS,
                    ctx_field::SRV_TABLE,
                    ctx_field::SRV_DIRTY,
                )
            };
            let context = context_of(kind, arguments)?;
            let index = (right as u16 >> 2) as usize;
            let record = (left as usize)
                .wrapping_add(records)
                .wrapping_add(index * view_slot::SIZE);
            let buffer = BufferView {
                format: f as u8,
                address: c,
                size: d,
                stride: e,
            };
            let (flag_bits, resource_view) = if unordered {
                (BUFFER_UNORDERED, buffer.unordered(memory, addresses))
            } else {
                (0, buffer.shader(memory, addresses))
            };
            let resource = buffer_resource(memory, addresses, d, flag_bits);
            effects.call(DeviceCmd::PlacedView {
                unordered,
                resource,
                view: resource_view,
                handle: memory.u64(record + view_slot::HANDLE),
            });
            effects.write("slot", context + table + 8 * index, 8, record as u64);
            effects.write(
                "dirty",
                context + ctx_field::DIRTY,
                8,
                earlier.dirty | (is_dirty << (right & 3)),
            );
        }
        Step4bKind::SrvFromData(_) => {
            let record = (left as usize)
                .wrapping_add(view_slot::SRV_RECORDS)
                .wrapping_add((right as usize).wrapping_mul(view_slot::SIZE));
            let resource_view = BufferView {
                format: FORMAT_RAW,
                address: bound,
                size: d,
                stride: 0,
            }
            .shader(memory, addresses);
            let resource = buffer_resource(memory, addresses, d, 0);
            effects.call(DeviceCmd::PlacedView {
                unordered: false,
                resource,
                view: resource_view,
                handle: memory.u64(record + view_slot::HANDLE),
            });
            effects.result = Some(record as u64);
        }
        Step4bKind::BufferCreate => {
            let given = buffer_given(memory, right as usize);
            let address = if given != 0 { given } else { bound };
            if let Some(place) = buffer_placement(memory, addresses, left as usize, address) {
                effects.call(place);
            }
            buffer_kept(memory, addresses, &mut effects, arguments, earlier, address);
            effects.result = Some(1);
        }
    }
    Some(effects)
}

/// The value the title's allocator handed the entry, read back from where the entry kept it.
fn bound_after(memory: &dyn Memory, category: Step4bKind, arguments: [u64; 6]) -> u64 {
    match category {
        Step4bKind::RenderTargetView | Step4bKind::DepthStencilView => {
            memory.u64(arguments[0] as usize + target_view::HANDLE)
        }
        Step4bKind::CbvFromData(_) => {
            CbvSlot::of(category, arguments).map_or(0, |slot| memory.u64(slot.kept()))
        }
        Step4bKind::SrvFromData(_) => context_of(category, arguments).map_or(0, |context| {
            memory.u64(
                context
                    .wrapping_add(ctx_field::KEPT_SRV)
                    .wrapping_add(8 * arguments[1] as usize),
            )
        }),
        Step4bKind::BufferCreate => memory.u64(arguments[0] as usize + buffer_field::ADDRESS),
        _ => 0,
    }
}

/// What the native body would have done on the call the title body just finished with `result`, or
/// `None` where the title left the entry on a path the native body leaves to it or could not finish.
pub(crate) fn expected(
    memory: &dyn Memory,
    addresses: &Addresses,
    category: Step4bKind,
    arguments: [u64; 6],
    earlier: &Before,
    result: u64,
) -> Option<Effects> {
    if category == Step4bKind::BufferCreate && category.returned(result) == 0 {
        return None;
    }
    effects(
        memory,
        addresses,
        category,
        arguments,
        earlier,
        bound_after(memory, category, arguments),
    )
}

/// Taps the function table of each device the entry of `kind` calls, and tells whether its calls are heard.
///
/// # Safety
/// The device globals of `at` must each be null or point at a live title device.
pub(crate) unsafe fn tap_device(
    memory: &dyn Memory,
    addresses: &Addresses,
    category: Step4bKind,
) -> bool {
    let tapped = |global: usize| {
        let device = memory.u64(global) as usize;
        let table = if device == 0 {
            0
        } else {
            memory.u64(device) as usize
        };
        table != 0 && unsafe { DeviceTap::install(table) }
    };
    tapped(addresses.device)
        && (category != Step4bKind::BufferCreate || tapped(addresses.placing_device))
}

/// Everything a native entry needs at run time.
#[derive(Clone, Copy)]
pub struct Step4bRuntime {
    pub title: Step4bTitle,
    pub at: Addresses,
    pub bridge: Step4bBridge,
}

static RUNTIME: OnceLock<Step4bRuntime> = OnceLock::new();

impl Step4bRuntime {
    unsafe fn bind(&self, kind: Step4bKind, arguments: [u64; 6]) -> u64 {
        let raw_handle = |take: HandleFn| {
            let mut raw_handle = 0;
            unsafe { take(&raw mut raw_handle) };
            raw_handle
        };
        match kind {
            Step4bKind::RenderTargetView => raw_handle(self.title.rtv_handle),
            Step4bKind::DepthStencilView => raw_handle(self.title.dsv_handle),
            Step4bKind::CbvFromData(class) | Step4bKind::SrvFromData(class) => {
                let constants = matches!(kind, Step4bKind::CbvFromData(_));
                let (take, keep) = match (class, constants) {
                    (ContextClass::Gfx, true) => {
                        (self.title.gfx_ring_take, self.title.gfx_keep_cbv)
                    }
                    (ContextClass::Gfx, false) => {
                        (self.title.gfx_ring_take, self.title.gfx_keep_srv)
                    }
                    (ContextClass::Compute, true) => {
                        (self.title.compute_ring_take, self.title.compute_keep_cbv)
                    }
                    (ContextClass::Compute, false) => {
                        (self.title.compute_ring_take, self.title.compute_keep_srv)
                    }
                };
                let context =
                    (arguments[0] as usize).wrapping_sub(class.command_buffer()) as *mut u8;
                unsafe {
                    let claimed = take(context, arguments[3] as u32, cbv_slot::RING_ALIGNMENT);
                    if arguments[3] != 0 {
                        ptr::copy(arguments[2] as *const u8, claimed, arguments[3] as usize);
                    }
                    keep(context, arguments[1], claimed, 0);
                    claimed as u64
                }
            }
            _ => 0,
        }
    }

    unsafe fn perform(&self, effects: &Effects) {
        for write in effects.writes.iter().flatten() {
            unsafe { write.apply() };
        }
        for command in effects.calls.iter().flatten() {
            unsafe { command.send(&self.bridge, self.device(command)) };
        }
    }

    unsafe fn device(&self, cmd: &DeviceCmd) -> *mut c_void {
        let global = if matches!(cmd, DeviceCmd::PlacedResource { .. }) {
            self.at.placing_device
        } else {
            self.at.device
        };
        unsafe { load::<*mut c_void>(global as *mut u8, 0) }
    }

    unsafe fn buffer_bytes(&self, buffer: *mut u8, initial: *mut u8, raw_bytes: u32) -> *mut u8 {
        let requested = |field| {
            if initial.is_null() {
                ptr::null_mut()
            } else {
                unsafe { load::<*mut u8>(initial, field) }
            }
        };
        let given = requested(buffer_field::INIT_ADDRESS);
        if !given.is_null() {
            return given;
        }
        unsafe {
            let pool = load::<u8>(buffer, buffer_field::POOL);
            let claimed = (self.title.buffer_take)(
                ((pool >> 3) & 3) as u32,
                (pool & 3) as u32,
                raw_bytes,
                buffer_field::ALIGNMENT,
            );
            if claimed.is_null() {
                return claimed;
            }
            store(
                buffer,
                buffer_field::POOL,
                load::<u8>(buffer, buffer_field::POOL) | buffer_field::POOL_OWNS_BYTES,
            );
            let payload = requested(buffer_field::INIT_DATA);
            if !payload.is_null() {
                ptr::copy(
                    payload,
                    claimed,
                    load::<u64>(initial, buffer_field::INIT_DATA_LEN) as usize,
                );
            }
            claimed
        }
    }

    unsafe fn create_buffer(&self, memory: &dyn Memory, arguments: [u64; 6]) -> u64 {
        let (buffer, initial) = (arguments[0] as *mut u8, arguments[1] as *mut u8);
        let earlier = snapshot(memory, Step4bKind::BufferCreate, arguments);
        let shape = buffer_shape(memory, buffer as usize);
        let address = unsafe { self.buffer_bytes(buffer, initial, shape.bytes) };
        if address.is_null() {
            return 0;
        }
        if let Some(place) = buffer_placement(memory, &self.at, buffer as usize, address as u64) {
            let result = unsafe { place.send(&self.bridge, self.device(&place)) };
            unsafe { (self.title.check_result)(result) };
            if result < 0 {
                let pool = unsafe { load::<u16>(buffer, buffer_field::POOL) };
                if pool as u8 & buffer_field::POOL_OWNS_BYTES != 0 {
                    unsafe { (self.title.buffer_give_back)((pool & 0xff03) as u32, address) };
                }
                return 0;
            }
        }
        if shape.usage & buffer_field::USAGE_VIEWED != 0 {
            let mut raw_handle = 0u64;
            unsafe {
                (self.title.view_handle)(&raw mut raw_handle);
                store(buffer, buffer_field::VIEW, raw_handle);
            }
        }
        let mut effects = Effects::default();
        buffer_kept(
            memory,
            &self.at,
            &mut effects,
            arguments,
            &earlier,
            address as u64,
        );
        unsafe { self.perform(&effects) };
        1
    }

    /// Runs the native body of `kind` on the title's arguments and gives the value the entry returns.
    ///
    /// # Safety
    /// `args` must be the arguments of a live call of that title entry, on a title thread.
    pub unsafe fn run(&self, category: Step4bKind, arguments: [u64; 6]) -> u64 {
        let memory = unsafe { ProcessMemory::new() };
        if category == Step4bKind::BufferCreate {
            return unsafe { self.create_buffer(&memory, arguments) };
        }
        let bound = unsafe { self.bind(category, arguments) };
        let earlier = snapshot(&memory, category, arguments);
        let Some(effects) = effects(&memory, &self.at, category, arguments, &earlier, bound) else {
            let record = memory.u64(arguments[0] as usize + texture_field::VIEW_RECORD) as *mut u8;
            return unsafe {
                (self.title.view_from_info)(record, arguments[2] as u32, arguments[1] as u32)
            };
        };
        unsafe { self.perform(&effects) };
        if category == Step4bKind::Sampler {
            unsafe { self.run(Step4bKind::Publish, [arguments[1], 1, 0, 0, 0, 0]) };
        }
        effects.result.unwrap_or(0)
    }
}

/// The `extern "win64"` entries the detours jump to; each does nothing until the runtime is set.
pub mod entry {
    use super::{ContextClass, RUNTIME, Step4bKind};

    fn run(category: Step4bKind, arguments: [u64; 6]) -> u64 {
        RUNTIME
            .get()
            .map_or(0, |rt| unsafe { rt.run(category, arguments) })
    }

    pub extern "win64" fn srv_create(resource: u64, descriptor: u64, raw_handle: u64) {
        run(
            Step4bKind::ShaderResourceView,
            [resource, descriptor, raw_handle, 0, 0, 0],
        );
    }

    pub extern "win64" fn uav_create(resource: u64, descriptor: u64, raw_handle: u64) {
        run(
            Step4bKind::UnorderedAccessView,
            [resource, descriptor, raw_handle, 0, 0, 0],
        );
    }

    pub extern "win64" fn sampler_create(descriptor: u64, raw_handle: u64) {
        run(Step4bKind::Sampler, [descriptor, raw_handle, 0, 0, 0, 0]);
    }

    pub extern "win64" fn publish_record(raw_handle: u64, category: u64) {
        run(Step4bKind::Publish, [raw_handle, category, 0, 0, 0, 0]);
    }

    pub extern "win64" fn rtv_create(resource_view: u64, parameters: u64) {
        run(
            Step4bKind::RenderTargetView,
            [resource_view, parameters, 0, 0, 0, 0],
        );
    }

    pub extern "win64" fn dsv_create(resource_view: u64, parameters: u64) {
        run(
            Step4bKind::DepthStencilView,
            [resource_view, parameters, 0, 0, 0, 0],
        );
    }

    pub extern "win64" fn gfx_cbv_slot_at(
        buffer: u64,
        code: u64,
        base: u64,
        displacement: u64,
        size: u64,
    ) {
        run(
            Step4bKind::CbvAt(ContextClass::Gfx),
            [buffer, code, base, displacement, size, 0],
        );
    }

    pub extern "win64" fn compute_cbv_slot_at(
        buffer: u64,
        code: u64,
        base: u64,
        displacement: u64,
        size: u64,
    ) {
        run(
            Step4bKind::CbvAt(ContextClass::Compute),
            [buffer, code, base, displacement, size, 0],
        );
    }

    pub extern "win64" fn gfx_cbv_slot_at_ring_address(
        buffer: u64,
        code: u64,
        address: u64,
        size: u64,
    ) {
        run(
            Step4bKind::CbvAtRingAddress(ContextClass::Gfx),
            [buffer, code, address, size, 0, 0],
        );
    }

    pub extern "win64" fn compute_cbv_slot_at_ring_address(
        buffer: u64,
        code: u64,
        address: u64,
        size: u64,
    ) {
        run(
            Step4bKind::CbvAtRingAddress(ContextClass::Compute),
            [buffer, code, address, size, 0, 0],
        );
    }

    pub extern "win64" fn gfx_cbv_slot_from_data(
        buffer: u64,
        slot: u64,
        payload: u64,
        size: u64,
    ) -> u64 {
        run(
            Step4bKind::CbvFromData(ContextClass::Gfx),
            [buffer, slot, payload, size, 0, 0],
        )
    }

    pub extern "win64" fn compute_cbv_slot_from_data(
        buffer: u64,
        slot: u64,
        payload: u64,
        size: u64,
    ) -> u64 {
        run(
            Step4bKind::CbvFromData(ContextClass::Compute),
            [buffer, slot, payload, size, 0, 0],
        )
    }

    pub extern "win64" fn texture_default_view(texture: u64, first: u64, second: u64) -> u64 {
        run(
            Step4bKind::TextureDefaultView,
            [texture, first, second, 0, 0, 0],
        )
    }

    pub extern "win64" fn placed_srv_create(resource: u64, resource_view: u64, raw_handle: u64) {
        run(
            Step4bKind::PlacedSrv,
            [resource, resource_view, raw_handle, 0, 0, 0],
        );
    }

    pub extern "win64" fn gfx_srv_slot_buffer_at(
        buffer: u64,
        code: u64,
        address: u64,
        size: u64,
        stride: u64,
        format: u64,
    ) {
        run(
            Step4bKind::SrvBufferAt(ContextClass::Gfx),
            [buffer, code, address, size, stride, format],
        );
    }

    pub extern "win64" fn compute_srv_slot_buffer_at(
        buffer: u64,
        code: u64,
        address: u64,
        size: u64,
        stride: u64,
        format: u64,
    ) {
        run(
            Step4bKind::SrvBufferAt(ContextClass::Compute),
            [buffer, code, address, size, stride, format],
        );
    }

    pub extern "win64" fn gfx_uav_slot_buffer_at(
        buffer: u64,
        code: u64,
        address: u64,
        size: u64,
        stride: u64,
        format: u64,
    ) {
        run(
            Step4bKind::UavBufferAt(ContextClass::Gfx),
            [buffer, code, address, size, stride, format],
        );
    }

    pub extern "win64" fn compute_uav_slot_buffer_at(
        buffer: u64,
        code: u64,
        address: u64,
        size: u64,
        stride: u64,
        format: u64,
    ) {
        run(
            Step4bKind::UavBufferAt(ContextClass::Compute),
            [buffer, code, address, size, stride, format],
        );
    }

    pub extern "win64" fn gfx_srv_slot_from_data(
        buffer: u64,
        slot: u64,
        payload: u64,
        size: u64,
    ) -> u64 {
        run(
            Step4bKind::SrvFromData(ContextClass::Gfx),
            [buffer, slot, payload, size, 0, 0],
        )
    }

    pub extern "win64" fn compute_srv_slot_from_data(
        buffer: u64,
        slot: u64,
        payload: u64,
        size: u64,
    ) -> u64 {
        run(
            Step4bKind::SrvFromData(ContextClass::Compute),
            [buffer, slot, payload, size, 0, 0],
        )
    }

    pub extern "win64" fn buffer_create(buffer: u64, initial: u64) -> u64 {
        run(Step4bKind::BufferCreate, [buffer, initial, 0, 0, 0, 0])
    }
}

/// One title entry of this batch: its address, its export name, its first bytes and what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step4bTarget {
    pub baked: Baked,
    pub kind: Step4bKind,
}

const fn target(
    image_offset: usize,
    export: &'static str,
    hex: &str,
    category: Step4bKind,
) -> Step4bTarget {
    Step4bTarget {
        baked: Baked {
            rva: image_offset,
            export,
            prologue: prologue(hex),
        },
        kind: category,
    }
}

pub static NATIVE_TARGETS: [Step4bTarget; 21] = [
    target(
        title_rva::SRV_CREATE,
        "nvi_sga_desc_create_srv_164ee0",
        "564883ec204c89c64989d04889ca488b0d0b4e5f084989f1",
        Step4bKind::ShaderResourceView,
    ),
    target(
        title_rva::UAV_CREATE,
        "nvi_sga_desc_create_uav_16475f0",
        "564883ec304989d14889ca488b0dfe2611074c89c6488b01",
        Step4bKind::UnorderedAccessView,
    ),
    target(
        title_rva::SAMPLER_CREATE,
        "nvi_sga_desc_create_sampler_12b9800",
        "564883ec204889d64889ca488b0dee044a074989f0488b01",
        Step4bKind::Sampler,
    ),
    target(
        title_rva::PUBLISH_RECORD,
        "nvi_sga_desc_publish_record_4ecc830",
        "4883ec284989c985d275228b05bfa77102498d4401ff4983",
        Step4bKind::Publish,
    ),
    target(
        title_rva::RTV_CREATE,
        "nvi_sga_rtv_create_cc2960",
        "5657534883ec40488d5c24204889cf4889d64889d9e8e600",
        Step4bKind::RenderTargetView,
    ),
    target(
        title_rva::DSV_CREATE,
        "nvi_sga_dsv_create_14a6940",
        "5657534883ec40488d5c24284889cf4889d64889d9e8d600",
        Step4bKind::DepthStencilView,
    ),
    target(
        title_rva::GFX_CBV_SLOT_AT,
        "nvi_sga_gfx_cbv_slot_from_address_4da8e70",
        "41565657534883ec380fb7fa89d6488b942480000000c1ef",
        Step4bKind::CbvAt(ContextClass::Gfx),
    ),
    target(
        title_rva::COMPUTE_CBV_SLOT_AT,
        "nvi_sga_cmp_cbv_slot_from_address_4e6d0a0",
        "41565657534883ec380fb7fa89d6488b942480000000c1ef",
        Step4bKind::CbvAt(ContextClass::Compute),
    ),
    target(
        title_rva::GFX_CBV_SLOT_AT_RING_ADDRESS,
        "nvi_sga_gfx_cbv_slot_from_ring_address_4da8e40",
        "4883ec284c89c04c8b05f26283024c894c24204429c04189",
        Step4bKind::CbvAtRingAddress(ContextClass::Gfx),
    ),
    target(
        title_rva::COMPUTE_CBV_SLOT_AT_RING_ADDRESS,
        "nvi_sga_cmp_cbv_slot_from_ring_address_4e6cdf0",
        "4883ec284c89c04c8b05422377024c894c24204429c04189",
        Step4bKind::CbvAtRingAddress(ContextClass::Compute),
    ),
    target(
        title_rva::GFX_CBV_SLOT_FROM_DATA,
        "nvi_sga_gfx_cbv_slot_from_data_4d9f510",
        "4157415641545657534883ec384c89cb4c8da180d8feff4d",
        Step4bKind::CbvFromData(ContextClass::Gfx),
    ),
    target(
        title_rva::COMPUTE_CBV_SLOT_FROM_DATA,
        "nvi_sga_cmp_cbv_slot_from_data_4eeccb0",
        "4157415641545657534883ec384c89ce4c8da100ddfeff4c",
        Step4bKind::CbvFromData(ContextClass::Compute),
    ),
    target(
        title_rva::TEXTURE_DEFAULT_VIEW,
        "nvi_sga_desc_texture_srv_set_min_mip_555eb70",
        "564883ec3089d04889ca488b4928837a080074104489c241",
        Step4bKind::TextureDefaultView,
    ),
    target(
        title_rva::PLACED_SRV_CREATE,
        "nvi_sga_desc_create_placed_srv_4ecc800",
        "564883ec204c89c64989d04889ca488b0debd488034989f1",
        Step4bKind::PlacedSrv,
    ),
    target(
        title_rva::GFX_SRV_SLOT_BUFFER_AT,
        "nvi_sga_gfx_srv_slot_buffer_at_address_4d9dce0",
        "41574156415541545657534881eca0000000c5fb120586e3",
        Step4bKind::SrvBufferAt(ContextClass::Gfx),
    ),
    target(
        title_rva::COMPUTE_SRV_SLOT_BUFFER_AT,
        "nvi_sga_cmp_srv_slot_buffer_at_address_4e32500",
        "41574156415541545657534881eca0000000c5fb1205669b",
        Step4bKind::SrvBufferAt(ContextClass::Compute),
    ),
    target(
        title_rva::GFX_UAV_SLOT_BUFFER_AT,
        "nvi_sga_gfx_uav_slot_buffer_at_address_a71de0",
        "41574156565755534881ec98000000408aac24f80000004c",
        Step4bKind::UavBufferAt(ContextClass::Gfx),
    ),
    target(
        title_rva::COMPUTE_UAV_SLOT_BUFFER_AT,
        "nvi_sga_cmp_uav_slot_buffer_at_address_511f160",
        "415741564154565755534881eca0000000448ab424080100",
        Step4bKind::UavBufferAt(ContextClass::Compute),
    ),
    target(
        title_rva::GFX_SRV_SLOT_FROM_DATA,
        "nvi_sga_gfx_srv_slot_from_data_4d9f200",
        "4157415641545657534881ec980000004d89ce4c8db980d8",
        Step4bKind::SrvFromData(ContextClass::Gfx),
    ),
    target(
        title_rva::COMPUTE_SRV_SLOT_FROM_DATA,
        "nvi_sga_cmp_srv_slot_from_data_4eecb40",
        "4157415641545657534881ec980000004d89ce4c8da100dd",
        Step4bKind::SrvFromData(ContextClass::Compute),
    ),
    target(
        title_rva::BUFFER_CREATE,
        "nvi_sga_gbuf_create_resource_6dc20",
        "41574156565755534881ec980000000fb7410c0fb7690e48",
        Step4bKind::BufferCreate,
    ),
];

/// The native target at `rva`.
pub fn native_target(image_offset: usize) -> Option<&'static Step4bTarget> {
    NATIVE_TARGETS
        .iter()
        .find(|target| target.baked.rva == image_offset)
}

pub(crate) fn is_native_rva(image_offset: usize) -> bool {
    native_target(image_offset).is_some()
}

/// The address of the native entry that replaces the title entry at `rva`.
pub fn native_entry(image_offset: usize) -> Option<usize> {
    let record = match image_offset {
        title_rva::SRV_CREATE => entry::srv_create as *const (),
        title_rva::UAV_CREATE => entry::uav_create as *const (),
        title_rva::SAMPLER_CREATE => entry::sampler_create as *const (),
        title_rva::PUBLISH_RECORD => entry::publish_record as *const (),
        title_rva::RTV_CREATE => entry::rtv_create as *const (),
        title_rva::DSV_CREATE => entry::dsv_create as *const (),
        title_rva::GFX_CBV_SLOT_AT => entry::gfx_cbv_slot_at as *const (),
        title_rva::COMPUTE_CBV_SLOT_AT => entry::compute_cbv_slot_at as *const (),
        title_rva::GFX_CBV_SLOT_AT_RING_ADDRESS => entry::gfx_cbv_slot_at_ring_address as *const (),
        title_rva::COMPUTE_CBV_SLOT_AT_RING_ADDRESS => {
            entry::compute_cbv_slot_at_ring_address as *const ()
        }
        title_rva::GFX_CBV_SLOT_FROM_DATA => entry::gfx_cbv_slot_from_data as *const (),
        title_rva::COMPUTE_CBV_SLOT_FROM_DATA => entry::compute_cbv_slot_from_data as *const (),
        title_rva::TEXTURE_DEFAULT_VIEW => entry::texture_default_view as *const (),
        title_rva::PLACED_SRV_CREATE => entry::placed_srv_create as *const (),
        title_rva::GFX_SRV_SLOT_BUFFER_AT => entry::gfx_srv_slot_buffer_at as *const (),
        title_rva::COMPUTE_SRV_SLOT_BUFFER_AT => entry::compute_srv_slot_buffer_at as *const (),
        title_rva::GFX_UAV_SLOT_BUFFER_AT => entry::gfx_uav_slot_buffer_at as *const (),
        title_rva::COMPUTE_UAV_SLOT_BUFFER_AT => entry::compute_uav_slot_buffer_at as *const (),
        title_rva::GFX_SRV_SLOT_FROM_DATA => entry::gfx_srv_slot_from_data as *const (),
        title_rva::COMPUTE_SRV_SLOT_FROM_DATA => entry::compute_srv_slot_from_data as *const (),
        title_rva::BUFFER_CREATE => entry::buffer_create as *const (),
        _ => return None,
    };
    Some(record as usize)
}

/// Applies the mode read from `VELO_SGA_STEP4B`.
///
/// # Safety
/// The title image of `size` bytes must be mapped at `base` with no title thread running yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize, bridge: Option<Step4bBridge>) -> Report {
    unsafe { apply(mode_from_env(), base, size, bridge) }
}

/// `Off` touches nothing. `Check` verifies every prologue and wraps each entry in the live per-call
/// comparison of `sga_live`, which always runs the title's own body. `Native` detours the entries
/// onto the bridge, and refuses all of them when one is not the code it was cut from.
///
/// # Safety
/// The title image of `size` bytes must be mapped at `base` with no title thread running yet.
#[cfg(windows)]
pub unsafe fn apply(
    mode: SgaStep4Mode,
    base: usize,
    size: usize,
    bridge: Option<Step4bBridge>,
) -> Report {
    use super::{FunctionTarget, RecompStatus};

    let mut report = Report {
        mode,
        ..Report::default()
    };
    if mode == SgaStep4Mode::Off {
        return report;
    }
    let function = |baked: &'static Baked, replacement| FunctionTarget {
        name: baked.export,
        offset: baked.rva,
        prologue: baked.prologue.as_slice(),
        replacement,
    };
    for target in &NATIVE_TARGETS {
        let baked = &target.baked;
        match unsafe { super::verify_target(base, size, &function(baked, 0)) } {
            RecompStatus::Done => report.verified += 1,
            status => {
                report.mismatched += 1;
                tracing::warn!(
                    rva = baked.rva,
                    name = baked.export,
                    ?status,
                    "sga step 4b: prologue differs"
                );
            }
        }
    }
    tracing::info!(
        ?mode,
        verified = report.verified,
        mismatched = report.mismatched,
        "sga step 4b: prologues checked"
    );
    if mode.installs_checks() {
        let sites = super::sga_live::STEP4B_SITES;
        report.installed = unsafe { super::sga_live::install(base, size, sites.clone()) };
        report.refused = sites.len() - report.installed;
        tracing::info!(
            installed = report.installed,
            refused = report.refused,
            "sga step 4b: live per-call checks installed"
        );
        return report;
    }
    if report.mismatched != 0 {
        tracing::warn!(
            mismatched = report.mismatched,
            "sga step 4b: native refused, an entry is not the code the targets were cut from"
        );
        return report;
    }
    let Some(bridge) = bridge else {
        tracing::warn!("sga step 4b: native refused, no host bridge");
        return report;
    };
    let Some(mut pool) = super::DetourPool::new(base) else {
        tracing::warn!("sga step 4b: native refused, no stub memory near the image");
        return report;
    };
    let runtime = Step4bRuntime {
        title: unsafe { Step4bTitle::from_image(base) },
        at: Addresses::from_image(base),
        bridge,
    };
    if RUNTIME.set(runtime).is_err() {
        tracing::warn!("sga step 4b: native refused, already applied");
        return report;
    }
    for target in &NATIVE_TARGETS {
        let baked = &target.baked;
        let Some(replacement) = native_entry(baked.rva) else {
            report.refused += 1;
            continue;
        };
        match unsafe { super::install_detour(base, size, &mut pool, &function(baked, replacement)) }
        {
            RecompStatus::Done => report.installed += 1,
            status => {
                report.refused += 1;
                tracing::warn!(
                    rva = baked.rva,
                    name = baked.export,
                    ?status,
                    "sga step 4b: detour refused"
                );
            }
        }
    }
    tracing::info!(
        installed = report.installed,
        refused = report.refused,
        "sga step 4b: native entries installed"
    );
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sga_record::{PROLOGUE_LEN, baked_targets};
    use crate::{sga_step3, sga_step4};
    use std::array;
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::mem;

    const MANIFEST: &str = include_str!("../testdata/sga_step1_to_step4b_detours.json");
    const SAMPLER_DISTANCE: u64 = 0x40_0000;
    const RING_GPU_BASE: u64 = 0x9_0000_0000;
    const RING_ADDRESS_BASE: u64 = 0x7_0000_0100;
    const RING_BASE: u64 = 0x5_0000_0000;
    const RESOURCE: u64 = 0x4e50_0000;
    const DESC: u64 = 0xde5c_0000;
    const HANDLE: u64 = 0x4a4d_1e00;
    const CONTEXT_BYTES: usize = 0x1_3000;
    const VIEW_SLOT_BYTES: usize = 0x4_2000;
    const VIEW_FROM_INFO_RESULT: u64 = 0x77;
    const REMAP_BASE: u64 = 0x6_0000_0000;
    const REMAP_LEN: u64 = 0x1000_0000;
    const REMAP_TO: u64 = 0xa_0000_0000;
    const SAMPLES: u64 = 0x5_0000_0001;
    const SHAPE: u64 = 0x1_0001_0000_0001;
    const PLACED: u64 = 0x91ac_ed00;

    fn block(raw_bytes: usize) -> usize {
        Box::leak(vec![0u64; raw_bytes.div_ceil(8)].into_boxed_slice()).as_mut_ptr() as usize
    }

    fn poke<T>(location: usize, value: T) {
        unsafe { (location as *mut T).write_unaligned(value) }
    }

    fn peek<T: Copy>(location: usize) -> T {
        unsafe { (location as *const T).read_unaligned() }
    }

    fn peek_words<const N: usize>(location: usize) -> [u64; N] {
        array::from_fn(|data_word| peek(location + 8 * data_word))
    }

    struct World {
        at: Addresses,
        device: usize,
        placer: usize,
    }

    fn world(device_writes_views: bool) -> World {
        let cells = block(0x100);
        let device = block(0x40);
        let placer = block(0x40);
        let addresses = Addresses {
            device: cells,
            sampler_distance: cells + 8,
            ring_gpu_base: cells + 0x10,
            ring_address_base: cells + 0x18,
            ring_base: cells + 0x20,
            default_views: cells + 0x28,
            placing_device: cells + 0x80,
            remap_base: cells + 0x88,
            remap_len: cells + 0x90,
            remap_to: cells + 0x98,
            buffer_samples: cells + 0xa0,
            pool_count: cells + 0xa8,
            resource_iid: cells + 0xb0,
            format_bits: block(0x200),
            format_layouts: block(0x200),
        };
        poke(
            device + device_field::WRITES_VIEWS_ITSELF,
            device_writes_views as u8,
        );
        poke(addresses.device, device as u64);
        poke(addresses.placing_device, placer as u64);
        poke(addresses.sampler_distance, SAMPLER_DISTANCE);
        poke(addresses.ring_gpu_base, RING_GPU_BASE);
        poke(addresses.ring_address_base, RING_ADDRESS_BASE);
        poke(addresses.ring_base, RING_BASE);
        poke(addresses.remap_base, REMAP_BASE);
        poke(addresses.remap_len, REMAP_LEN);
        poke(addresses.remap_to, REMAP_TO);
        poke(addresses.buffer_samples, SAMPLES);
        for (format, bit_pattern, layout) in [(0x27, 32u32, 22u32), (0x1c, 64, 56), (2, 4, 9)] {
            poke(addresses.format_bits + 4 * (format - 1), bit_pattern);
            poke(addresses.format_layouts + 4 * (format - 1), layout);
        }
        World {
            at: addresses,
            device,
            placer,
        }
    }

    fn planned(
        world: &World,
        category: Step4bKind,
        arguments: [u64; 6],
        bound: u64,
    ) -> Option<Effects> {
        let memory = unsafe { ProcessMemory::new() };
        effects(
            &memory,
            &world.at,
            category,
            arguments,
            &snapshot(&memory, category, arguments),
            bound,
        )
    }

    const fn wrote(name: &'static str, location: usize, raw_bytes: u8, value: u64) -> Write {
        Write {
            name,
            element: 0,
            at: location,
            bytes: raw_bytes,
            value,
        }
    }

    fn made(call: Option<DeviceCmd>, stores: &[Write], result: Option<u64>) -> Option<Effects> {
        let mut writes = [None; MAX_WRITES];
        for (slot, write) in writes.iter_mut().zip(stores) {
            *slot = Some(*write);
        }
        assert!(stores.len() <= MAX_WRITES);
        Some(Effects {
            calls: [call, None],
            writes,
            result,
        })
    }

    fn only(call: DeviceCmd) -> Option<Effects> {
        made(Some(call), &[], None)
    }

    #[test]
    fn the_batch_is_off_unless_its_own_variable_asks_for_it() {
        assert_eq!(ENV, "VELO_SGA_STEP4B");
        assert_ne!(ENV, SgaStep4Mode::ENV);
        assert_eq!(mode_from_env(), SgaStep4Mode::Off);
    }

    #[test]
    fn the_manifest_lists_every_step_1_to_4b_detour_by_address_with_its_prologue_and_export() {
        let strings = |lookup_key: &str| -> Vec<&'static str> {
            let needle = format!("\"{lookup_key}\": \"");
            MANIFEST
                .match_indices(&needle)
                .map(|(location, _)| {
                    MANIFEST[location + needle.len()..]
                        .split('"')
                        .next()
                        .unwrap()
                })
                .collect()
        };
        let unhex = |contents: &str| -> Vec<u8> {
            (0..contents.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&contents[index..index + 2], 16).unwrap())
                .collect()
        };
        let rvas: Vec<usize> = strings("rva")
            .into_iter()
            .map(|contents| usize::from_str_radix(contents.trim_start_matches("0x"), 16).unwrap())
            .collect();
        let prologues: Vec<Vec<u8>> = strings("expected_prologue_hex")
            .into_iter()
            .map(unhex)
            .collect();
        let exports = strings("hal_export_name");
        let manifest: Vec<(usize, &[u8], &str)> = rvas
            .iter()
            .zip(&prologues)
            .zip(&exports)
            .map(|((image_offset, prologue), export)| (*image_offset, prologue.as_slice(), *export))
            .collect();
        let ours: Vec<(usize, &[u8], &str)> = baked_targets()
            .chain(sga_step3::NATIVE_TARGETS.iter().map(|target| &target.baked))
            .chain(sga_step4::NATIVE_TARGETS.iter().map(|target| &target.baked))
            .chain(NATIVE_TARGETS.iter().map(|target| &target.baked))
            .map(|baked| (baked.rva, &baked.prologue[..], baked.export))
            .collect();
        assert_eq!(ours.len(), 53 + NATIVE_TARGETS.len());
        assert_eq!(ours, manifest);
        assert_eq!(MANIFEST.matches('{').count(), ours.len());
        let distinct: BTreeSet<usize> = rvas.iter().copied().collect();
        assert_eq!(distinct.len(), rvas.len());
        for target in &NATIVE_TARGETS {
            let baked = &target.baked;
            assert!(
                baked.export.starts_with("nvi_sga_")
                    && baked.export.ends_with(&format!("_{:x}", baked.rva)),
                "{}",
                baked.export
            );
            assert_eq!(native_target(baked.rva), Some(target));
            assert!(native_entry(baked.rva).is_some(), "{}", baked.export);
            assert!(is_native_rva(baked.rva));
        }
        let twins = [title_rva::GFX_CBV_SLOT_AT, title_rva::COMPUTE_CBV_SLOT_AT]
            .map(|image_offset| native_target(image_offset).unwrap());
        assert_eq!(twins[0].baked.prologue, twins[1].baked.prologue);
        assert_ne!(
            native_entry(twins[0].baked.rva),
            native_entry(twins[1].baked.rva)
        );
        assert_eq!(native_entry(0x4e3_1bb0), None);
        assert!(!sga_step4::deferred().any(|record| is_native_rva(record.rva)));
    }

    #[test]
    fn every_tapped_device_call_decodes_to_the_command_it_makes() {
        let memory = unsafe { ProcessMemory::new() };
        let described = block(0x20);
        poke(described, [0x11u64, 0x1_0000_0022, 0x33]);
        let at = described as u64;
        let decoded = |slot, arguments: [u64; 4]| {
            let [left, right, c, d] = arguments;
            DeviceCmd::from_call(
                &DeviceCall {
                    slot,
                    args: [left, right, c, d, 0, 0],
                },
                &memory,
            )
        };
        let cases = [
            (
                0x88,
                [at, HANDLE, 0, 0],
                DeviceCmd::ConstantBufferView {
                    location: 0x11,
                    size: 0x22,
                    handle: HANDLE,
                },
            ),
            (
                0x90,
                [RESOURCE, DESC, HANDLE, 0],
                DeviceCmd::ShaderResourceView {
                    resource: RESOURCE,
                    desc: DESC,
                    handle: HANDLE,
                },
            ),
            (
                0x98,
                [RESOURCE, 5, DESC, HANDLE],
                DeviceCmd::UnorderedAccessView {
                    resource: RESOURCE,
                    counter: 5,
                    desc: DESC,
                    handle: HANDLE,
                },
            ),
            (
                0xa0,
                [RESOURCE, at, HANDLE, 0],
                DeviceCmd::RenderTargetView {
                    resource: RESOURCE,
                    desc: [0x11, 0x1_0000_0022, 0x33],
                    handle: HANDLE,
                },
            ),
            (
                0xa8,
                [RESOURCE, at, HANDLE, 0],
                DeviceCmd::DepthStencilView {
                    resource: RESOURCE,
                    desc: [0x11, 0x1_0000_0022, 0x33],
                    handle: HANDLE,
                },
            ),
            (
                0xc0,
                [0x9_0000_0001, 7, 8, 0x9_0000_0002],
                DeviceCmd::CopyDescriptors {
                    count: 1,
                    to: 7,
                    from: 8,
                    kind: 2,
                },
            ),
            (
                0x1e8,
                [DESC, HANDLE, 0, 0],
                DeviceCmd::Sampler {
                    desc: DESC,
                    handle: HANDLE,
                },
            ),
        ];
        for (slot, arguments, command) in cases {
            assert_eq!(decoded(slot, arguments), Some(command), "{slot:#x}");
            assert_eq!(command.slot(), slot);
            assert_eq!(
                decode(
                    &DeviceCall {
                        slot,
                        args: [arguments[0], arguments[1], arguments[2], arguments[3], 0, 0]
                    },
                    &memory
                ),
                command.fields()
            );
        }
        assert_eq!(
            decoded(0xa0, [RESOURCE, 0, HANDLE, 0]),
            Some(DeviceCmd::RenderTargetView {
                resource: RESOURCE,
                desc: [0; 3],
                handle: HANDLE
            })
        );
        assert_eq!(decoded(0x80, [0; 4]), None);
        let names: BTreeSet<&str> = cases
            .iter()
            .map(|(_, _, command)| command.fields().0)
            .collect();
        assert_eq!(names.len(), cases.len());
        assert!(
            cases
                .iter()
                .all(|(slot, arguments, command)| DeviceCmd::passed(
                    &DeviceCall {
                        slot: *slot,
                        args: [arguments[0], arguments[1], arguments[2], arguments[3], 0, 0]
                    },
                    &memory
                ) == Some(*command))
        );
        assert_eq!(
            cases[3].2.fields().1,
            vec![
                ("resource", 0, RESOURCE),
                ("handle", 0, HANDLE),
                ("desc", 0, 0x11),
                ("desc", 1, 0x1_0000_0022),
                ("desc", 2, 0x33)
            ]
        );
    }

    #[test]
    fn a_placed_call_decodes_to_its_descriptions_without_their_padding_or_to_where_its_caller_keeps_them()
     {
        let memory = unsafe { ProcessMemory::new() };
        let resource = block(0x40);
        let resource_view = block(0x40);
        poke(
            resource,
            [
                0xffff_ffff_0000_0001u64,
                2,
                3,
                4,
                5,
                6,
                0xeeee_eeee_0002_0004,
                0x77,
            ],
        );
        poke(
            resource_view,
            [
                0x1_0000_0027u64,
                0xdddd_dddd_0000_1688,
                0,
                0x40,
                0xcccc_cccc_0000_0001,
                0x99,
                0x16,
                0xbbbb_bbbb_0000_0000,
            ],
        );
        let positioned = |slot| DeviceCall {
            slot,
            args: [resource as u64, resource_view as u64, HANDLE, 0, 0, 0],
        };
        let described = [1, 2, 3, 4, 5, 6, 0x2_0004];
        let shader = DeviceCmd::PlacedView {
            unordered: false,
            resource: described,
            view: [
                0x1_0000_0027,
                0x1688,
                0,
                0x40,
                1,
                0x99,
                0x16,
                0xbbbb_bbbb_0000_0000,
            ],
            handle: HANDLE,
        };
        let unordered = DeviceCmd::PlacedView {
            unordered: true,
            resource: described,
            view: [
                0x1_0000_0027,
                0xdddd_dddd_0000_1688,
                0,
                0x40,
                1,
                0x99,
                0x16,
                0,
            ],
            handle: HANDLE,
        };
        let retained = DeviceCmd::PlacedViewAt {
            resource: resource as u64,
            view: resource_view as u64,
            handle: HANDLE,
        };
        assert_eq!(
            DeviceCmd::from_call(&positioned(0x230), &memory),
            Some(shader)
        );
        assert_eq!(
            DeviceCmd::from_call(&positioned(0x238), &memory),
            Some(unordered)
        );
        assert_eq!(
            DeviceCmd::passed(&positioned(0x230), &memory),
            Some(retained)
        );
        assert_eq!(
            DeviceCmd::passed(&positioned(0x238), &memory),
            Some(unordered)
        );
        assert_eq!(decode(&positioned(0x230), &memory), shader.fields());
        assert_eq!(
            Step4bKind::PlacedSrv.decoder()(&positioned(0x230), &memory),
            retained.fields()
        );
        assert_eq!(
            Step4bKind::SrvFromData(ContextClass::Gfx).decoder()(&positioned(0x230), &memory),
            shader.fields()
        );
        assert_eq!(
            [shader.slot(), unordered.slot(), retained.slot()],
            [0x230, 0x238, 0x230]
        );
        assert_ne!(shader.fields().0, unordered.fields().0);
        assert_eq!(shader.fields().1.len(), 16);
        assert_eq!(
            shader.fields().1[..2],
            [("handle", 0, HANDLE), ("resource", 0, 1)]
        );
        assert_eq!(shader.fields().1[15], ("view", 7, 0xbbbb_bbbb_0000_0000));
        assert_eq!(
            retained.fields().1,
            vec![
                ("resource", 0, resource as u64),
                ("view", 0, resource_view as u64),
                ("handle", 0, HANDLE)
            ]
        );

        let call = DeviceCall {
            slot: 0x428,
            args: [0xadd0, resource as u64, 0x5_ffff_fffe, 0xc1ea, 0x11d, 0x0a7],
        };
        let created = DeviceCmd::PlacedResource {
            address: 0xadd0,
            desc: [1, 2, 3, 4, 5, 6, 0xeeee_eeee_0002_0004, 0x77],
            state: 0xffff_fffe,
            clear: 0xc1ea,
            iid: 0x11d,
            out: 0x0a7,
        };
        assert_eq!(DeviceCmd::from_call(&call, &memory), Some(created));
        assert_eq!(created.slot(), 0x428);
        assert_eq!(created.fields().1.len(), 13);
        assert_eq!(
            created.fields().1[4..6],
            [("out", 0, 0x0a7), ("desc", 0, 1)]
        );
    }

    #[test]
    fn a_view_a_sampler_and_a_publish_make_the_one_device_call_of_their_arguments() {
        let world = world(true);
        assert_eq!(
            planned(
                &world,
                Step4bKind::ShaderResourceView,
                [RESOURCE, DESC, HANDLE, 0, 0, 0],
                0
            ),
            only(DeviceCmd::ShaderResourceView {
                resource: RESOURCE,
                desc: DESC,
                handle: HANDLE
            })
        );
        assert_eq!(
            planned(
                &world,
                Step4bKind::UnorderedAccessView,
                [RESOURCE, DESC, HANDLE, 0, 0, 0],
                0
            ),
            only(DeviceCmd::UnorderedAccessView {
                resource: RESOURCE,
                counter: 0,
                desc: DESC,
                handle: HANDLE
            })
        );
        assert_eq!(
            planned(&world, Step4bKind::Sampler, [DESC, HANDLE, 0, 0, 0, 0], 0),
            only(DeviceCmd::Sampler {
                desc: DESC,
                handle: HANDLE
            })
        );
        assert_eq!(
            planned(&world, Step4bKind::Publish, [HANDLE, 1, 0, 0, 0, 0], 0),
            only(DeviceCmd::CopyDescriptors {
                count: 1,
                to: HANDLE + SAMPLER_DISTANCE,
                from: HANDLE,
                kind: 1
            })
        );
        assert_eq!(
            planned(&world, Step4bKind::Publish, [HANDLE, 0, 0, 0, 0, 0], 0),
            Some(Effects::default())
        );
        assert_eq!(
            planned(
                &world,
                Step4bKind::Publish,
                [HANDLE, 1 << 32, 0, 0, 0, 0],
                0
            ),
            Some(Effects::default())
        );
        assert_eq!(
            planned(
                &world,
                Step4bKind::PlacedSrv,
                [RESOURCE, DESC, HANDLE, 0, 0, 0],
                0
            ),
            only(DeviceCmd::PlacedViewAt {
                resource: RESOURCE,
                view: DESC,
                handle: HANDLE
            })
        );
    }

    struct Viewed {
        view: usize,
        texture: usize,
        params: usize,
    }

    fn viewed() -> Viewed {
        let viewed = Viewed {
            view: block(0x40),
            texture: block(0x60),
            params: block(0x20),
        };
        poke(viewed.view + target_view::TEXTURE, viewed.texture as u64);
        poke(viewed.texture + texture_field::RESOURCE, RESOURCE);
        poke(viewed.params, [2u32, 3, 0x55]);
        viewed
    }

    impl Viewed {
        fn shaped(&self, category: u8, multisampled: bool, layers: u16, format: u8) -> [u64; 6] {
            poke(self.texture + texture_field::KIND, category);
            poke(
                self.texture + texture_field::MULTISAMPLED,
                if multisampled { 4u8 } else { 0 },
            );
            poke(self.texture + texture_field::ARRAY_SIZE, layers);
            poke(self.texture + texture_field::FORMAT, format);
            [self.view as u64, self.params as u64, 0, 0, 0, 0]
        }

        fn kept(&self) -> Write {
            wrote("handle", self.view + target_view::HANDLE, 8, HANDLE)
        }
    }

    #[test]
    fn a_render_target_view_is_described_by_the_kind_layers_and_samples_of_its_texture() {
        let world = world(true);
        let viewed = viewed();
        let entire = 0x3_0000_0002;
        let tail = 0x55_0000_0003;
        let cases: [(u8, bool, u16, u8, [u64; 3]); 8] = [
            (1, false, 1, 0, [0x4_0000_001c, 2, 0]),
            (2, false, 6, 0x29, [0x5_0000_0029, entire, 0x55]),
            (1, true, 1, 0, [0x6_0000_001c, 0, 0]),
            (2, true, 2, 0, [0x7_0000_001c, tail, 0]),
            (3, true, 9, 0, [0x8_0000_001c, entire, 0x55]),
            (3, false, 1, 0, [0x8_0000_001c, entire, 0x55]),
            (0, false, 1, 0, [0x2_0000_001c, 0, 0]),
            (4, true, 9, 0, [0x1c, 0, 0]),
        ];
        for (category, multisampled, layers, requested, descriptor) in cases {
            poke(viewed.params + target_view::PARAM_FORMAT, requested);
            let arguments = viewed.shaped(category, multisampled, layers, 0x1c);
            let call = DeviceCmd::RenderTargetView {
                resource: RESOURCE,
                desc: descriptor,
                handle: HANDLE,
            };
            assert_eq!(
                planned(&world, Step4bKind::RenderTargetView, arguments, HANDLE),
                made(Some(call), &[viewed.kept()], None),
                "{category} {multisampled} {layers}"
            );
        }
    }

    #[test]
    fn a_depth_view_is_described_by_its_layers_and_samples_and_flags_stencil_only_on_a_stencil_format()
     {
        let world = world(true);
        let viewed = viewed();
        let cases: [(u8, u8, bool, u16, u8, u8, [u64; 3]); 6] = [
            (0x28, 1, false, 1, 1, 1, [0x3_0000_0028, 0x2_0000_0001, 0]),
            (
                0x76,
                1,
                false,
                4,
                1,
                1,
                [0x4_0000_0076, 0x2_0000_0003, 0x55_0000_0003],
            ),
            (0x14, 3, true, 4, 0, 1, [0x5_0000_0014, 2, 0]),
            (0x14, 2, true, 2, 0, 0, [0x6_0000_0014, 0x3_0000_0000, 0x55]),
            (
                0x76,
                1,
                false,
                1,
                1,
                0xfe,
                [0x3_0000_0076, 0x2_0000_0001, 0],
            ),
            (
                0x76,
                3,
                false,
                4,
                0,
                0xff,
                [0x3_0000_0076, 0x2_0000_0002, 0],
            ),
        ];
        for (format, category, multisampled, layers, depth_flags, stencil_flag, descriptor) in cases
        {
            poke(viewed.params + target_view::PARAM_DEPTH_FLAGS, depth_flags);
            poke(
                viewed.params + target_view::PARAM_STENCIL_FLAG,
                stencil_flag,
            );
            let arguments = viewed.shaped(category, multisampled, layers, format);
            let call = DeviceCmd::DepthStencilView {
                resource: RESOURCE,
                desc: descriptor,
                handle: HANDLE,
            };
            assert_eq!(
                planned(&world, Step4bKind::DepthStencilView, arguments, HANDLE),
                made(Some(call), &[viewed.kept()], None),
                "{format:#x} {category} {multisampled} {layers}"
            );
        }
    }

    struct Slotted {
        context: usize,
        buffer: u64,
        record: usize,
        views: usize,
    }

    fn slotted(class: ContextClass, index: usize) -> Slotted {
        let context = block(CONTEXT_BYTES);
        let record = context + ctx_field::CBV_RECORDS + index * cbv_record::SIZE;
        let views = block(0x20);
        poke(record + cbv_record::HEADER, 0xdead_5fffu32);
        poke(record + cbv_record::RESOURCE, RESOURCE);
        poke(record + cbv_record::HANDLE, views as u64);
        poke(context + ctx_field::DIRTY, 0x8000_0000_0000_0001u64);
        Slotted {
            context,
            buffer: (context + class.command_buffer()) as u64,
            record,
            views,
        }
    }

    impl Slotted {
        fn rewritten(&self, total: u64, displacement: u64) -> [Write; 4] {
            [
                wrote("count", self.record + cbv_slot::COUNT, 4, total),
                wrote("header", self.record + cbv_record::HEADER, 2, 0x5010),
                wrote("offset", self.record + cbv_slot::OFFSET, 4, displacement),
                wrote("resource", self.record + cbv_record::RESOURCE, 8, 0),
            ]
        }

        fn inline_view(&self, location: u64, sixteenths: u64) -> [Write; 2] {
            [
                wrote("view", self.views, 8, location + 0x10_0000_0000_0000),
                wrote(
                    "view_size",
                    self.views + 8,
                    8,
                    0x2_403c_0000_0000 | sixteenths,
                ),
            ]
        }

        fn marked(&self, index: usize, is_dirty: u64) -> [Write; 2] {
            [
                wrote(
                    "dirty",
                    self.context + ctx_field::DIRTY,
                    8,
                    0x8000_0000_0000_0001 | is_dirty,
                ),
                wrote(
                    "slot",
                    self.context + ctx_field::CBV_TABLE + 8 * index,
                    8,
                    self.record as u64,
                ),
            ]
        }
    }

    #[test]
    fn a_cbv_slot_at_an_address_rewrites_its_record_marks_its_stage_and_views_the_rounded_bytes() {
        const BASE: u64 = 0x9_0000_0000;
        let arguments = |slotted: &Slotted| {
            [
                slotted.buffer,
                0xabcd_0016,
                BASE,
                0x1_0000_0120,
                0x1_0000_0235,
                0,
            ]
        };
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let slotted = slotted(class, 5);
            let record = slotted.rewritten(0x1000_0023, 0x120);
            let marked = slotted.marked(5, 0x4000);
            let call = DeviceCmd::ConstantBufferView {
                location: BASE + 0x120,
                size: 0x240,
                handle: slotted.views as u64,
            };
            assert_eq!(
                planned(
                    &world(true),
                    Step4bKind::CbvAt(class),
                    arguments(&slotted),
                    0
                ),
                made(
                    Some(call),
                    &[
                        record[0], record[1], record[2], record[3], marked[0], marked[1]
                    ],
                    None
                )
            );
            let resource_view = slotted.inline_view(BASE + 0x120, 0x24);
            assert_eq!(
                planned(
                    &world(false),
                    Step4bKind::CbvAt(class),
                    arguments(&slotted),
                    0
                ),
                made(
                    None,
                    &[
                        record[0],
                        record[1],
                        record[2],
                        record[3],
                        resource_view[0],
                        resource_view[1],
                        marked[0],
                        marked[1]
                    ],
                    None
                )
            );
        }
        let graphics = slotted(ContextClass::Gfx, 5);
        let as_compute = planned(
            &world(true),
            Step4bKind::CbvAt(ContextClass::Compute),
            arguments(&graphics),
            0,
        );
        assert_ne!(
            as_compute,
            planned(
                &world(true),
                Step4bKind::CbvAt(ContextClass::Gfx),
                arguments(&graphics),
                0
            )
        );
    }

    #[test]
    fn a_cbv_slot_at_a_ring_address_is_the_slot_at_its_wrapped_offset_from_the_ring_base() {
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let slotted = slotted(class, 9);
            let world = world(true);
            let ring = planned(
                &world,
                Step4bKind::CbvAtRingAddress(class),
                [slotted.buffer, 0x25, 0x7_0000_0040, 0x80, 0, 0],
                0,
            );
            let record = slotted.rewritten(8, 0xffff_ff40);
            let marked = slotted.marked(9, 0x2000);
            let call = DeviceCmd::ConstantBufferView {
                location: RING_ADDRESS_BASE + 0xffff_ff40,
                size: 0x80,
                handle: slotted.views as u64,
            };
            assert_eq!(
                ring,
                made(
                    Some(call),
                    &[
                        record[0], record[1], record[2], record[3], marked[0], marked[1]
                    ],
                    None
                )
            );
            let direct = [
                slotted.buffer,
                0x25,
                RING_ADDRESS_BASE,
                0xffff_ff40,
                0x80,
                0,
            ];
            assert_eq!(ring, planned(&world, Step4bKind::CbvAt(class), direct, 0));
        }
    }

    #[test]
    fn a_cbv_slot_from_data_views_the_ring_bytes_it_was_given_and_returns_its_record() {
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let slotted = slotted(class, 7);
            let claimed = RING_BASE + 0x1_0000_0480;
            let arguments = [slotted.buffer, 7, 0xda7a, 0x31, 0, 0];
            let record = slotted.rewritten(3, 0x480);
            let location = RING_GPU_BASE + 0x1_0000_0480;
            let call = DeviceCmd::ConstantBufferView {
                location,
                size: 0x40,
                handle: slotted.views as u64,
            };
            assert_eq!(
                planned(
                    &world(true),
                    Step4bKind::CbvFromData(class),
                    arguments,
                    claimed
                ),
                made(Some(call), &record, Some(slotted.record as u64))
            );
            let resource_view = slotted.inline_view(location, 4);
            assert_eq!(
                planned(
                    &world(false),
                    Step4bKind::CbvFromData(class),
                    arguments,
                    claimed
                ),
                made(
                    None,
                    &[
                        record[0],
                        record[1],
                        record[2],
                        record[3],
                        resource_view[0],
                        resource_view[1]
                    ],
                    Some(slotted.record as u64)
                )
            );
        }
    }

    struct Textured {
        texture: usize,
        record: usize,
        default_view: usize,
        views: usize,
    }

    fn textured(world: &World, category: u8) -> Textured {
        let textured = Textured {
            texture: block(0x60),
            record: block(0x20),
            default_view: block(0x20),
            views: block(0x20),
        };
        poke(textured.texture + texture_field::KIND, category);
        poke(
            textured.texture + texture_field::VIEW_RECORD,
            textured.record as u64,
        );
        poke(textured.record + view_record::HANDLE, textured.views as u64);
        poke(textured.default_view, [0xa1u64, 0xa2, 0xa3, 0xa4]);
        poke(
            world.at.default_views + 8 * category as usize,
            textured.default_view as u64,
        );
        textured
    }

    #[test]
    fn an_unplaced_texture_takes_the_default_view_of_its_kind_and_a_placed_one_is_left_to_the_title()
     {
        let copies = world(true);
        let textured = textured(&copies, 2);
        let arguments = [textured.texture as u64, 3, 4, 0, 0, 0];
        let call = DeviceCmd::CopyDescriptors {
            count: 1,
            to: textured.views as u64,
            from: textured.default_view as u64,
            kind: 0,
        };
        assert_eq!(
            planned(&copies, Step4bKind::TextureDefaultView, arguments, 0),
            only(call)
        );

        let writes = world(false);
        let textured = self::textured(&writes, 3);
        let arguments = [textured.texture as u64, 3, 4, 0, 0, 0];
        let copied: Vec<Write> = (0..4)
            .map(|data_word| Write {
                name: "view",
                element: data_word,
                at: textured.views + 8 * data_word as usize,
                bytes: 8,
                value: 0xa1 + data_word as u64,
            })
            .collect();
        assert_eq!(
            planned(&writes, Step4bKind::TextureDefaultView, arguments, 0),
            made(None, &copied, None)
        );

        poke(textured.texture + texture_field::PLACED_SIZE, 1u32);
        assert_eq!(
            planned(&writes, Step4bKind::TextureDefaultView, arguments, 0),
            None
        );
    }

    struct Bound {
        context: usize,
        buffer: u64,
        record: usize,
    }

    fn bound(class: ContextClass, records: usize, index: usize) -> Bound {
        let context = block(VIEW_SLOT_BYTES);
        let buffer = context + class.command_buffer();
        let record = buffer + records + index * view_slot::SIZE;
        poke(record + view_slot::HANDLE, HANDLE);
        poke(context + ctx_field::DIRTY, 0x8000_0000_0000_0100u64);
        Bound {
            context,
            buffer: buffer as u64,
            record,
        }
    }

    fn placed_view(unordered: bool, size: u64, resource_view: [u64; 8]) -> DeviceCmd {
        let flag_bits = if unordered { 0x2_0004 } else { 0 };
        DeviceCmd::PlacedView {
            unordered,
            resource: [1, 0, size, SHAPE, SAMPLES, SAMPLES, flag_bits],
            view: resource_view,
            handle: HANDLE,
        }
    }

    #[test]
    fn a_buffer_slot_views_the_bytes_at_its_address_counted_in_its_stride_or_its_format() {
        let world = world(true);
        let inside = REMAP_BASE + 0x40;
        let cases: [(u64, u64, u64, u8, [u64; 8], [u64; 8]); 5] = [
            (
                inside,
                0x100,
                0x10,
                0x1c,
                [
                    0x1_0000_001c,
                    0x1688,
                    0,
                    0x10_0000_0010,
                    0,
                    REMAP_TO + 0x40,
                    56,
                    0,
                ],
                [0x1_0000_001c, 0, 0x10_0000_0010, 0, 0, inside, 0, 0],
            ),
            (
                0x1234,
                0x100,
                0,
                0x27,
                [0x1_0000_0027, 0x1688, 0, 0x40, 1, 0x1234, 22, 0],
                [0x1_0000_0027, 0, 0x40, 0, 1, 0x1234, 0, 0],
            ),
            (
                0x1234,
                0x100,
                0,
                2,
                [0x1_0000_0002, 0x1688, 0, 1, 0, 0x1234, 9, 0],
                [0x1_0000_0002, 0, 1, 0, 0, 0x1234, 0, 0],
            ),
            (
                0x1234,
                0x100,
                0,
                0x80,
                [0x1_0000_0080, 0x1688, 0, 1, 0, 0x1234, 0, 0],
                [0x1_0000_0080, 0, 1, 0, 0, 0x1234, 0, 0],
            ),
            (
                0x1234,
                0x3_0000_0000,
                0x1_0000_0000,
                0x27,
                [0x1_0000_0027, 0x1688, 0, 3, 0, 0x1234, 22, 0],
                [0x1_0000_0027, 0, 1, 0, 0, 0x1234, 0, 0],
            ),
        ];
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            for (address, size, stride, format, shader, unordered) in cases {
                let arguments = |buffer| {
                    [
                        buffer,
                        0xabcd_0016,
                        address,
                        size,
                        stride,
                        format as u64 | 0xff00,
                    ]
                };
                let srv = bound(class, view_slot::SRV_RECORDS, 5);
                assert_eq!(srv.record - srv.context, class.command_buffer() + 0x1_fac0);
                let stores = [
                    wrote("slot", srv.context + 0x40 + 8 * 5, 8, srv.record as u64),
                    wrote("dirty", srv.context + 0x20, 8, 0x8000_0000_0000_0104),
                ];
                assert_eq!(
                    planned(
                        &world,
                        Step4bKind::SrvBufferAt(class),
                        arguments(srv.buffer),
                        0
                    ),
                    made(Some(placed_view(false, size, shader)), &stores, None),
                    "{format:#x} {stride:#x}"
                );
                let uav = bound(class, view_slot::UAV_RECORDS, 5);
                assert_eq!(uav.record - uav.context, class.command_buffer() + 0x2_e0c0);
                let stores = [
                    wrote("slot", uav.context + 0x39c0 + 8 * 5, 8, uav.record as u64),
                    wrote("dirty", uav.context + 0x20, 8, 0x8000_0000_0000_0140),
                ];
                assert_eq!(
                    planned(
                        &world,
                        Step4bKind::UavBufferAt(class),
                        arguments(uav.buffer),
                        0
                    ),
                    made(Some(placed_view(true, size, unordered)), &stores, None),
                    "{format:#x} {stride:#x}"
                );
            }
        }
    }

    #[test]
    fn only_an_address_inside_the_remapped_range_is_viewed_at_its_remapped_place() {
        let world = world(true);
        let srv = bound(ContextClass::Gfx, view_slot::SRV_RECORDS, 0);
        let latest = REMAP_LEN - 1;
        let places = [
            (REMAP_BASE, REMAP_TO),
            (REMAP_BASE - 1, REMAP_BASE - 1),
            (REMAP_BASE + latest, REMAP_TO + latest),
            (REMAP_BASE + REMAP_LEN, REMAP_BASE + REMAP_LEN),
        ];
        for (address, visited) in places {
            let planned = planned(
                &world,
                Step4bKind::SrvBufferAt(ContextClass::Gfx),
                [srv.buffer, 0, address, 0x40, 4, 0x27],
                0,
            );
            let resource_view = [0x1_0000_0027, 0x1688, 0, 0x4_0000_0010, 0, visited, 22, 0];
            assert_eq!(
                planned.unwrap().calls,
                [Some(placed_view(false, 0x40, resource_view)), None],
                "{address:#x}"
            );
        }
    }

    #[test]
    fn a_view_slot_from_data_views_the_ring_bytes_as_raw_words_and_returns_its_record() {
        let world = world(true);
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let slot = bound(class, view_slot::SRV_RECORDS, 7);
            let resource_view = [0x1_0000_0027, 0x1688, 0, 0x40, 1, REMAP_TO + 0x480, 22, 0];
            assert_eq!(
                planned(
                    &world,
                    Step4bKind::SrvFromData(class),
                    [slot.buffer, 7, 0xda7a, 0x102, 0, 0],
                    REMAP_BASE + 0x480
                ),
                made(
                    Some(placed_view(false, 0x102, resource_view)),
                    &[],
                    Some(slot.record as u64)
                )
            );
        }
    }

    struct Buffered {
        buffer: usize,
        init: usize,
    }

    fn buffered(elements: u32, stride: u16, usage: u16, pool: u8, pool_index: u16) -> Buffered {
        let buffered = Buffered {
            buffer: block(0x40),
            init: block(0x20),
        };
        poke(buffered.buffer + buffer_field::ELEMENTS, elements);
        poke(buffered.buffer + buffer_field::STRIDE, stride);
        poke(buffered.buffer + buffer_field::USAGE, usage);
        poke(buffered.buffer + buffer_field::POOL, pool);
        poke(buffered.buffer + buffer_field::POOL_INDEX, pool_index);
        buffered
    }

    impl Buffered {
        fn args(&self, with_initial: bool) -> [u64; 6] {
            [
                self.buffer as u64,
                if with_initial { self.init as u64 } else { 0 },
                0,
                0,
                0,
                0,
            ]
        }

        fn placed(&self, world: &World, address: u64, width: u64, flag_bits: u64) -> DeviceCmd {
            DeviceCmd::PlacedResource {
                address,
                desc: [1, 0, width, SHAPE, SAMPLES, SAMPLES, flag_bits, 0],
                state: 0xffff_ffff,
                clear: 0,
                iid: world.at.resource_iid as u64,
                out: (self.buffer + 0x20) as u64,
            }
        }
    }

    #[test]
    fn a_created_buffer_is_placed_at_its_remapped_bytes_and_viewed_when_it_holds_constants() {
        let address = REMAP_BASE + 0x1000;
        let viewed = world(true);
        poke(viewed.at.pool_count, 2u16);
        let constants = buffered(7, 0xf003, 0x94, 0x0a, 1);
        poke(constants.buffer + buffer_field::VIEW, HANDLE);
        let place = constants.placed(&viewed, REMAP_TO + 0x1000, 0x20, 0x2_0004);
        let resource_view = DeviceCmd::ConstantBufferView {
            location: REMAP_TO + 0x1000,
            size: 0x20,
            handle: HANDLE,
        };
        let retained = [
            wrote("pool", constants.buffer + 0x10, 1, 0x0e),
            wrote("address", constants.buffer + 0x18, 8, address),
        ];
        assert_eq!(
            planned(
                &viewed,
                Step4bKind::BufferCreate,
                constants.args(false),
                address
            ),
            Some(Effects {
                calls: [Some(place), Some(resource_view)],
                ..made(None, &retained, Some(1)).unwrap()
            })
        );

        let stored = world(false);
        poke(stored.at.pool_count, 2u16);
        let inline = [
            retained[0],
            retained[1],
            wrote(
                "view_location",
                HANDLE as usize,
                8,
                REMAP_TO + 0x1000 + 0x10_0000_0000_0000,
            ),
            wrote("view_size", HANDLE as usize + 8, 8, 0x2_403c_0000_0002),
        ];
        assert_eq!(
            planned(
                &stored,
                Step4bKind::BufferCreate,
                constants.args(false),
                address
            ),
            made(
                Some(constants.placed(&stored, REMAP_TO + 0x1000, 0x20, 0x2_0004)),
                &inline,
                Some(1)
            )
        );

        let exact = buffered(7, 3, 0x208, 0x08, 0);
        let retained = [
            wrote("pool", exact.buffer + 0x10, 1, 0x0c),
            wrote("address", exact.buffer + 0x18, 8, 0x1234),
            wrote("view", exact.buffer + 0x38, 8, 0x1234),
        ];
        assert_eq!(
            planned(&viewed, Step4bKind::BufferCreate, exact.args(true), 0x1234),
            made(
                Some(exact.placed(&viewed, 0x1234, 21, 0)),
                &retained,
                Some(1)
            )
        );
    }

    #[test]
    fn a_buffer_given_its_bytes_keeps_them_unowned_and_an_unplaced_one_has_no_resource() {
        let world = world(true);
        let given = REMAP_BASE + 0x2000;
        let vertices = buffered(0x10, 4, 1, 0x18, 0);
        poke(vertices.init + buffer_field::INIT_ADDRESS, given);
        let retained = [
            wrote("pool", vertices.buffer + 0x10, 1, 0x18),
            wrote("resource", vertices.buffer + 0x20, 8, 0),
            wrote("address", vertices.buffer + 0x18, 8, given),
            wrote("view", vertices.buffer + 0x38, 8, REMAP_TO + 0x2000),
        ];
        assert_eq!(
            planned(&world, Step4bKind::BufferCreate, vertices.args(true), 0xbad),
            made(None, &retained, Some(1))
        );
    }

    #[test]
    fn a_buffer_is_placed_when_its_pool_index_is_live_or_its_usage_and_pool_kind_ask_for_it() {
        let world = world(true);
        poke(world.at.pool_count, 2u16);
        let cases: [(u16, u8, u16, bool); 12] = [
            (0, 0, 1, true),
            (0, 0, 2, true),
            (0, 0, 3, false),
            (0, 0, 0, false),
            (0x100, 0x08, 0, true),
            (0x100, 0x10, 0, true),
            (0x100, 0x18, 0, false),
            (0x100, 0x07, 0, false),
            (0x300, 0x08, 0, true),
            (0x201, 0x10, 0, true),
            (0x101, 0x08, 0, false),
            (0x400, 0x08, 0, false),
        ];
        for (usage, pool, pool_index, positioned) in cases {
            let created = buffered(4, 4, usage, pool, pool_index);
            let planned = planned(
                &world,
                Step4bKind::BufferCreate,
                created.args(false),
                0x1234,
            )
            .unwrap();
            assert_eq!(
                planned.calls[0].is_some(),
                positioned,
                "{usage:#x} {pool:#x} {pool_index}"
            );
            assert_eq!(
                planned
                    .writes
                    .iter()
                    .flatten()
                    .any(|write| write.name == "resource"),
                !positioned
            );
        }
    }

    #[test]
    fn the_drift_of_an_entry_names_each_store_and_the_result_the_title_left_differently() {
        let memory = unsafe { ProcessMemory::new() };
        let cells = block(0x20);
        poke(cells, [0x1111_2222_3333_4444u64, 0x5555_6666_7777_8888, 9]);
        let stores = [
            wrote("word", cells, 2, 0x4444),
            wrote("dword", cells + 8, 4, 0x7777_8888),
            Write {
                name: "qword",
                element: 3,
                at: cells + 16,
                bytes: 8,
                value: 9,
            },
            wrote("byte", cells + 1, 1, 0x44),
        ];
        let effects = made(None, &stores, Some(7)).unwrap();
        assert_eq!(effects.drift(&memory, "Entry", 7), Vec::new());
        poke(cells, 0x1111_2222_3333_4545u64);
        poke(cells + 16, 8u64);
        let drifted = |field, element, native, xbox| Drift {
            command: 0,
            field,
            element,
            native,
            xbox,
        };
        assert_eq!(
            effects.drift(&memory, "Entry", 6),
            vec![
                drifted("word", 0, 0x4444, 0x4545),
                drifted("qword", 3, 9, 8),
                drifted("byte", 0, 0x44, 0x45),
                drifted("result", 0, 7, 6)
            ]
        );
        assert_eq!(Step4bKind::BufferCreate.returned(0xffff_ff01), 1);
        assert_eq!(
            Step4bKind::SrvFromData(ContextClass::Gfx).returned(0xffff_ff01),
            0xffff_ff01
        );
        let call = DeviceCmd::Sampler {
            desc: DESC,
            handle: HANDLE,
        };
        let effects = only(call).unwrap();
        assert_eq!(
            effects.calls_through(&[device_slot::SAMPLER]),
            vec![call.fields()]
        );
        assert_eq!(
            effects.calls_through(&[device_slot::COPY_DESCRIPTORS]),
            Vec::new()
        );
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Event {
        Device(usize, DeviceCmd),
        Handle(&'static str),
        RingTake {
            class: ContextClass,
            context: usize,
            bytes: u32,
            alignment: u32,
        },
        Keep {
            class: ContextClass,
            context: usize,
            slot: u64,
            taken: usize,
            flag: u32,
        },
        KeepView {
            class: ContextClass,
            context: usize,
            slot: u64,
            taken: usize,
            flag: u32,
        },
        BufferTake {
            pool: u32,
            kind: u32,
            bytes: u32,
            alignment: u32,
        },
        GiveBack {
            pool: u32,
            bytes: usize,
        },
        Checked(i32),
        ViewFromInfo {
            record: usize,
            first: u32,
            second: u32,
        },
    }

    thread_local! {
        static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
        static RING: RefCell<usize> = const { RefCell::new(0) };
        static BYTES: RefCell<usize> = const { RefCell::new(0) };
        static VIEWS: RefCell<usize> = const { RefCell::new(0) };
        static PLACING: RefCell<i32> = const { RefCell::new(0) };
    }

    fn push(event: Event) {
        EVENTS.with(|events| events.borrow_mut().push(event));
    }

    fn events() -> Vec<Event> {
        EVENTS.with(|events| mem::take(&mut *events.borrow_mut()))
    }

    fn sent(device: *mut c_void, slot: usize, arguments: [u64; 4]) {
        let [left, right, c, d] = arguments;
        let memory = unsafe { ProcessMemory::new() };
        push(Event::Device(
            device as usize,
            DeviceCmd::from_call(
                &DeviceCall {
                    slot,
                    args: [left, right, c, d, 0, 0],
                },
                &memory,
            )
            .unwrap(),
        ));
    }

    unsafe extern "system" fn constant_buffer_view(
        device: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::CONSTANT_BUFFER_VIEW,
            [descriptor as u64, raw_handle, 0, 0],
        );
    }

    unsafe extern "system" fn shader_resource_view(
        device: *mut c_void,
        resource: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::SHADER_RESOURCE_VIEW,
            [resource as u64, descriptor as u64, raw_handle, 0],
        );
    }

    unsafe extern "system" fn unordered_access_view(
        device: *mut c_void,
        resource: *mut c_void,
        counter: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::UNORDERED_ACCESS_VIEW,
            [
                resource as u64,
                counter as u64,
                descriptor as u64,
                raw_handle,
            ],
        );
    }

    unsafe extern "system" fn render_target_view(
        device: *mut c_void,
        resource: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::RENDER_TARGET_VIEW,
            [resource as u64, descriptor as u64, raw_handle, 0],
        );
    }

    unsafe extern "system" fn depth_stencil_view(
        device: *mut c_void,
        resource: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::DEPTH_STENCIL_VIEW,
            [resource as u64, descriptor as u64, raw_handle, 0],
        );
    }

    unsafe extern "system" fn copy_descriptors(
        device: *mut c_void,
        total: u32,
        destination: u64,
        origin: u64,
        category: u32,
    ) {
        sent(
            device,
            device_slot::COPY_DESCRIPTORS,
            [total as u64, destination, origin, category as u64],
        );
    }

    unsafe extern "system" fn sampler(
        device: *mut c_void,
        descriptor: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::SAMPLER,
            [descriptor as u64, raw_handle, 0, 0],
        );
    }

    unsafe extern "system" fn placed_shader_resource_view(
        device: *mut c_void,
        resource: *const c_void,
        resource_view: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::PLACED_SHADER_RESOURCE_VIEW,
            [resource as u64, resource_view as u64, raw_handle, 0],
        );
    }

    unsafe extern "system" fn placed_unordered_access_view(
        device: *mut c_void,
        resource: *const c_void,
        resource_view: *const c_void,
        raw_handle: u64,
    ) {
        sent(
            device,
            device_slot::PLACED_UNORDERED_ACCESS_VIEW,
            [resource as u64, resource_view as u64, raw_handle, 0],
        );
    }

    unsafe extern "system" fn placed_resource(
        device: *mut c_void,
        address: u64,
        descriptor: *const c_void,
        current_state: u32,
        clear: *const c_void,
        interface_id: *const c_void,
        output: *mut *mut c_void,
    ) -> i32 {
        let arguments = [
            address,
            descriptor as u64,
            current_state as u64,
            clear as u64,
            interface_id as u64,
            output as u64,
        ];
        let memory = unsafe { ProcessMemory::new() };
        push(Event::Device(
            device as usize,
            DeviceCmd::from_call(
                &DeviceCall {
                    slot: device_slot::PLACED_RESOURCE,
                    args: arguments,
                },
                &memory,
            )
            .unwrap(),
        ));
        let result = PLACING.with(|placing| *placing.borrow());
        if result >= 0 {
            unsafe { output.write(PLACED as *mut c_void) };
        }
        result
    }

    const BRIDGE: Step4bBridge = Step4bBridge {
        constant_buffer_view,
        shader_resource_view,
        unordered_access_view,
        render_target_view,
        depth_stencil_view,
        copy_descriptors,
        sampler,
        placed_shader_resource_view,
        placed_unordered_access_view,
        placed_resource,
    };

    unsafe extern "win64" fn rtv_handle(output: *mut u64) {
        push(Event::Handle("rtv"));
        unsafe { output.write(HANDLE) };
    }

    unsafe extern "win64" fn dsv_handle(output: *mut u64) {
        push(Event::Handle("dsv"));
        unsafe { output.write(HANDLE + 0x20) };
    }

    fn ring_take(class: ContextClass, context: *mut u8, raw_bytes: u32, alignment: u32) -> *mut u8 {
        push(Event::RingTake {
            class,
            context: context as usize,
            bytes: raw_bytes,
            alignment,
        });
        RING.with(|ring| *ring.borrow()) as *mut u8
    }

    unsafe extern "win64" fn gfx_ring_take(
        context: *mut u8,
        raw_bytes: u32,
        alignment: u32,
    ) -> *mut u8 {
        ring_take(ContextClass::Gfx, context, raw_bytes, alignment)
    }

    unsafe extern "win64" fn compute_ring_take(
        context: *mut u8,
        raw_bytes: u32,
        alignment: u32,
    ) -> *mut u8 {
        ring_take(ContextClass::Compute, context, raw_bytes, alignment)
    }

    unsafe extern "win64" fn gfx_keep_cbv(
        context: *mut u8,
        slot: u64,
        claimed: *mut u8,
        flag: u32,
    ) {
        push(Event::Keep {
            class: ContextClass::Gfx,
            context: context as usize,
            slot,
            taken: claimed as usize,
            flag,
        });
    }

    unsafe extern "win64" fn compute_keep_cbv(
        context: *mut u8,
        slot: u64,
        claimed: *mut u8,
        flag: u32,
    ) {
        push(Event::Keep {
            class: ContextClass::Compute,
            context: context as usize,
            slot,
            taken: claimed as usize,
            flag,
        });
    }

    unsafe extern "win64" fn view_from_info(record: *mut u8, first: u32, second: u32) -> u64 {
        push(Event::ViewFromInfo {
            record: record as usize,
            first,
            second,
        });
        VIEW_FROM_INFO_RESULT
    }

    unsafe extern "win64" fn gfx_keep_srv(
        context: *mut u8,
        slot: u64,
        claimed: *mut u8,
        flag: u32,
    ) {
        push(Event::KeepView {
            class: ContextClass::Gfx,
            context: context as usize,
            slot,
            taken: claimed as usize,
            flag,
        });
    }

    unsafe extern "win64" fn compute_keep_srv(
        context: *mut u8,
        slot: u64,
        claimed: *mut u8,
        flag: u32,
    ) {
        push(Event::KeepView {
            class: ContextClass::Compute,
            context: context as usize,
            slot,
            taken: claimed as usize,
            flag,
        });
    }

    unsafe extern "win64" fn buffer_take(
        pool: u32,
        category: u32,
        raw_bytes: u32,
        alignment: u32,
    ) -> *mut u8 {
        push(Event::BufferTake {
            pool,
            kind: category,
            bytes: raw_bytes,
            alignment,
        });
        BYTES.with(|claimed| *claimed.borrow()) as *mut u8
    }

    unsafe extern "win64" fn buffer_give_back(pool: u32, raw_bytes: *mut u8) {
        push(Event::GiveBack {
            pool,
            bytes: raw_bytes as usize,
        });
    }

    unsafe extern "win64" fn check_result(result: i32) {
        push(Event::Checked(result));
    }

    unsafe extern "win64" fn view_handle(output: *mut u64) {
        push(Event::Handle("view"));
        unsafe { output.write(VIEWS.with(|views| *views.borrow()) as u64) };
    }

    const TITLE: Step4bTitle = Step4bTitle {
        rtv_handle,
        dsv_handle,
        gfx_ring_take,
        compute_ring_take,
        gfx_keep_cbv,
        compute_keep_cbv,
        view_from_info,
        gfx_keep_srv,
        compute_keep_srv,
        buffer_take,
        buffer_give_back,
        check_result,
        view_handle,
    };

    fn ran(world: &World, category: Step4bKind, arguments: [u64; 6]) -> (u64, Vec<Event>) {
        let step4b_runtime = Step4bRuntime {
            title: TITLE,
            at: world.at,
            bridge: BRIDGE,
        };
        events();
        let result = unsafe { step4b_runtime.run(category, arguments) };
        (result, events())
    }

    #[test]
    fn the_native_views_send_their_one_call_to_the_device_and_a_sampler_is_then_published() {
        let world = world(true);
        let device = |command| Event::Device(world.device, command);
        let srv = DeviceCmd::ShaderResourceView {
            resource: RESOURCE,
            desc: DESC,
            handle: HANDLE,
        };
        assert_eq!(
            ran(
                &world,
                Step4bKind::ShaderResourceView,
                [RESOURCE, DESC, HANDLE, 0, 0, 0]
            ),
            (0, vec![device(srv)])
        );
        let uav = DeviceCmd::UnorderedAccessView {
            resource: RESOURCE,
            counter: 0,
            desc: DESC,
            handle: HANDLE,
        };
        assert_eq!(
            ran(
                &world,
                Step4bKind::UnorderedAccessView,
                [RESOURCE, DESC, HANDLE, 0, 0, 0]
            ),
            (0, vec![device(uav)])
        );
        let published = DeviceCmd::CopyDescriptors {
            count: 1,
            to: HANDLE + SAMPLER_DISTANCE,
            from: HANDLE,
            kind: 1,
        };
        assert_eq!(
            ran(&world, Step4bKind::Sampler, [DESC, HANDLE, 0, 0, 0, 0]),
            (
                0,
                vec![
                    device(DeviceCmd::Sampler {
                        desc: DESC,
                        handle: HANDLE
                    }),
                    device(published)
                ]
            )
        );
        assert_eq!(
            ran(&world, Step4bKind::Publish, [HANDLE, 1, 0, 0, 0, 0]),
            (0, vec![device(published)])
        );
        assert_eq!(
            ran(&world, Step4bKind::Publish, [HANDLE, 0, 0, 0, 0, 0]),
            (0, Vec::new())
        );
    }

    #[test]
    fn a_native_target_view_takes_its_handle_from_the_title_keeps_it_and_views_the_texture_resource()
     {
        let world = world(true);
        let viewed = viewed();
        let arguments = viewed.shaped(1, false, 1, 0x1c);
        let rtv = DeviceCmd::RenderTargetView {
            resource: RESOURCE,
            desc: [0x4_0000_001c, 2, 0],
            handle: HANDLE,
        };
        assert_eq!(
            ran(&world, Step4bKind::RenderTargetView, arguments),
            (
                0,
                vec![Event::Handle("rtv"), Event::Device(world.device, rtv)]
            )
        );
        assert_eq!(peek::<u64>(viewed.view + target_view::HANDLE), HANDLE);
        let dsv = DeviceCmd::DepthStencilView {
            resource: RESOURCE,
            desc: [0x3_0000_001c, 0x2_0000_0000, 0],
            handle: HANDLE + 0x20,
        };
        assert_eq!(
            ran(&world, Step4bKind::DepthStencilView, arguments),
            (
                0,
                vec![Event::Handle("dsv"), Event::Device(world.device, dsv)]
            )
        );
        assert_eq!(
            peek::<u64>(viewed.view + target_view::HANDLE),
            HANDLE + 0x20
        );
    }

    #[test]
    fn a_native_cbv_slot_at_an_address_leaves_exactly_the_record_the_title_would() {
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let slotted = slotted(class, 5);
            let arguments = [slotted.buffer, 0x16, 0x9_0000_0000, 0x120, 0x235, 0];
            let world = world(false);
            assert_eq!(
                ran(&world, Step4bKind::CbvAt(class), arguments),
                (0, Vec::new())
            );
            let record = [
                0,
                0xdead_5010_0000_0023,
                0x120 << 32,
                0,
                0,
                0,
                0,
                slotted.views as u64,
            ];
            assert_eq!(peek_words::<8>(slotted.record), record);
            assert_eq!(
                peek_words::<2>(slotted.views),
                [0x10_0009_0000_0120, 0x2_403c_0000_0024]
            );
            assert_eq!(
                peek::<u64>(slotted.context + ctx_field::DIRTY),
                0x8000_0000_0000_4001
            );
            assert_eq!(
                peek::<u64>(slotted.context + ctx_field::CBV_TABLE + 8 * 5),
                slotted.record as u64
            );
            assert_eq!(
                peek_words::<2>(slotted.context + ctx_field::CBV_TABLE + 8 * 4),
                [0, slotted.record as u64]
            );

            let ring = [slotted.buffer, 0x15, RING_ADDRESS_BASE + 0x40, 0x100, 0, 0];
            let world = self::world(true);
            let viewed = DeviceCmd::ConstantBufferView {
                location: RING_ADDRESS_BASE + 0x40,
                size: 0x100,
                handle: slotted.views as u64,
            };
            assert_eq!(
                ran(&world, Step4bKind::CbvAtRingAddress(class), ring),
                (0, vec![Event::Device(world.device, viewed)])
            );
            assert_eq!(
                peek_words::<8>(slotted.record),
                [
                    0,
                    0xdead_5010_0000_0010,
                    0x40 << 32,
                    0,
                    0,
                    0,
                    0,
                    slotted.views as u64
                ]
            );
            assert_eq!(
                peek::<u64>(slotted.context + ctx_field::DIRTY),
                0x8000_0000_0000_6001
            );
            assert_eq!(
                peek_words::<2>(slotted.views),
                [0x10_0009_0000_0120, 0x2_403c_0000_0024]
            );
        }
    }

    #[test]
    fn a_native_cbv_slot_from_data_copies_into_the_ring_keeps_the_slot_and_then_rewrites_its_record()
     {
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let slotted = slotted(class, 7);
            let world = world(true);
            let ring = block(0x40);
            poke(world.at.ring_base, ring as u64 - 0x480);
            RING.with(|claimed| *claimed.borrow_mut() = ring);
            let payload = block(0x40);
            poke(
                payload,
                [
                    0x0102_0304_0506_0708u64,
                    0x1112_1314_1516_1718,
                    0x2122_2324_2526_2728,
                    0x3132_3334_3536_3738,
                ],
            );
            let (result, events) = ran(
                &world,
                Step4bKind::CbvFromData(class),
                [slotted.buffer, 7, payload as u64, 0x19, 0, 0],
            );
            let viewed = DeviceCmd::ConstantBufferView {
                location: RING_GPU_BASE + 0x480,
                size: 0x20,
                handle: slotted.views as u64,
            };
            assert_eq!(result, slotted.record as u64);
            assert_eq!(
                events,
                [
                    Event::RingTake {
                        class,
                        context: slotted.context,
                        bytes: 0x19,
                        alignment: 0x10
                    },
                    Event::Keep {
                        class,
                        context: slotted.context,
                        slot: 7,
                        taken: ring,
                        flag: 0
                    },
                    Event::Device(world.device, viewed),
                ]
            );
            assert_eq!(
                peek_words::<5>(ring),
                [
                    0x0102_0304_0506_0708,
                    0x1112_1314_1516_1718,
                    0x2122_2324_2526_2728,
                    0x38,
                    0
                ]
            );
            assert_eq!(
                peek_words::<8>(slotted.record),
                [
                    0,
                    0xdead_5010_0000_0001,
                    0x480 << 32,
                    0,
                    0,
                    0,
                    0,
                    slotted.views as u64
                ]
            );
            assert_eq!(
                peek::<u64>(slotted.context + ctx_field::DIRTY),
                0x8000_0000_0000_0001
            );
        }
    }

    #[test]
    fn a_native_default_view_copies_or_writes_the_record_and_hands_a_placed_texture_to_the_title() {
        let copies = world(true);
        let textured = textured(&copies, 1);
        let arguments = [textured.texture as u64, 3, 4, 0, 0, 0];
        let call = DeviceCmd::CopyDescriptors {
            count: 1,
            to: textured.views as u64,
            from: textured.default_view as u64,
            kind: 0,
        };
        assert_eq!(
            ran(&copies, Step4bKind::TextureDefaultView, arguments),
            (0, vec![Event::Device(copies.device, call)])
        );
        assert_eq!(peek_words::<4>(textured.views), [0; 4]);

        let writes = world(false);
        let textured = self::textured(&writes, 1);
        let arguments = [textured.texture as u64, 3, 4, 0, 0, 0];
        assert_eq!(
            ran(&writes, Step4bKind::TextureDefaultView, arguments),
            (0, Vec::new())
        );
        assert_eq!(peek_words::<4>(textured.views), [0xa1, 0xa2, 0xa3, 0xa4]);

        poke(textured.texture + texture_field::PLACED_SIZE, 0x40u32);
        poke(textured.views, [0u64; 4]);
        let left = Event::ViewFromInfo {
            record: textured.record,
            first: 4,
            second: 3,
        };
        assert_eq!(
            ran(&writes, Step4bKind::TextureDefaultView, arguments),
            (VIEW_FROM_INFO_RESULT, vec![left])
        );
        assert_eq!(peek_words::<4>(textured.views), [0; 4]);
    }

    #[test]
    fn a_native_buffer_slot_sends_its_placed_view_binds_its_record_and_marks_its_stage() {
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let world = world(true);
            let arguments = |buffer| [buffer, 0x16, 0x1234, 0x100, 0, 0x27];
            let srv = bound(class, view_slot::SRV_RECORDS, 5);
            let call = placed_view(
                false,
                0x100,
                [0x1_0000_0027, 0x1688, 0, 0x40, 1, 0x1234, 22, 0],
            );
            assert_eq!(
                ran(
                    &world,
                    Step4bKind::SrvBufferAt(class),
                    arguments(srv.buffer)
                ),
                (0, vec![Event::Device(world.device, call)])
            );
            assert_eq!(
                peek_words::<2>(srv.context + ctx_field::SRV_TABLE + 8 * 4),
                [0, srv.record as u64]
            );
            assert_eq!(
                peek::<u64>(srv.context + ctx_field::DIRTY),
                0x8000_0000_0000_0104
            );
            assert_eq!(peek::<u64>(srv.context + ctx_field::UAV_TABLE + 8 * 5), 0);

            let uav = bound(class, view_slot::UAV_RECORDS, 5);
            let call = placed_view(true, 0x100, [0x1_0000_0027, 0, 0x40, 0, 1, 0x1234, 0, 0]);
            assert_eq!(
                ran(
                    &world,
                    Step4bKind::UavBufferAt(class),
                    arguments(uav.buffer)
                ),
                (0, vec![Event::Device(world.device, call)])
            );
            assert_eq!(
                peek_words::<2>(uav.context + ctx_field::UAV_TABLE + 8 * 4),
                [0, uav.record as u64]
            );
            assert_eq!(
                peek::<u64>(uav.context + ctx_field::DIRTY),
                0x8000_0000_0000_0140
            );
            assert_eq!(peek::<u64>(uav.context + ctx_field::SRV_TABLE + 8 * 5), 0);
        }
    }

    #[test]
    fn a_native_view_slot_from_data_copies_into_the_ring_keeps_the_slot_and_views_the_copy() {
        for class in [ContextClass::Gfx, ContextClass::Compute] {
            let slot = bound(class, view_slot::SRV_RECORDS, 7);
            let world = world(true);
            poke(world.at.remap_len, 0u64);
            let ring = block(0x40);
            RING.with(|claimed| *claimed.borrow_mut() = ring);
            let payload = block(0x40);
            poke(
                payload,
                [
                    0x0102_0304_0506_0708u64,
                    0x1112_1314_1516_1718,
                    0x2122_2324_2526_2728,
                    0x3132_3334_3536_3738,
                ],
            );
            let (result, events) = ran(
                &world,
                Step4bKind::SrvFromData(class),
                [slot.buffer, 7, payload as u64, 0x19, 0, 0],
            );
            let call = placed_view(
                false,
                0x19,
                [0x1_0000_0027, 0x1688, 0, 6, 1, ring as u64, 22, 0],
            );
            assert_eq!(result, slot.record as u64);
            assert_eq!(
                events,
                [
                    Event::RingTake {
                        class,
                        context: slot.context,
                        bytes: 0x19,
                        alignment: 0x10
                    },
                    Event::KeepView {
                        class,
                        context: slot.context,
                        slot: 7,
                        taken: ring,
                        flag: 0
                    },
                    Event::Device(world.device, call),
                ]
            );
            assert_eq!(
                peek_words::<5>(ring),
                [
                    0x0102_0304_0506_0708,
                    0x1112_1314_1516_1718,
                    0x2122_2324_2526_2728,
                    0x38,
                    0
                ]
            );
            assert_eq!(
                peek::<u64>(slot.context + ctx_field::DIRTY),
                0x8000_0000_0000_0100
            );
        }
    }

    #[test]
    fn a_native_placed_view_hands_the_device_the_descriptions_where_the_caller_keeps_them() {
        let world = world(true);
        let resource = block(0x40);
        let resource_view = block(0x40);
        poke(resource, [1u64, 0, 0x80, SHAPE, SAMPLES, SAMPLES, 0]);
        poke(
            resource_view,
            [0x1_0000_0027u64, 0x1688, 0, 0x20, 1, 0x1234, 22, 0],
        );
        let call = placed_view(
            false,
            0x80,
            [0x1_0000_0027, 0x1688, 0, 0x20, 1, 0x1234, 22, 0],
        );
        assert_eq!(
            ran(
                &world,
                Step4bKind::PlacedSrv,
                [resource as u64, resource_view as u64, HANDLE, 0, 0, 0]
            ),
            (0, vec![Event::Device(world.device, call)])
        );
    }

    fn lent(raw_bytes: usize, views: usize, placing: i32) {
        BYTES.with(|claimed| *claimed.borrow_mut() = raw_bytes);
        VIEWS.with(|raw_handle| *raw_handle.borrow_mut() = views);
        PLACING.with(|result| *result.borrow_mut() = placing);
    }

    #[test]
    fn a_native_buffer_takes_its_bytes_fills_them_places_itself_and_then_views_its_constants() {
        let world = world(true);
        poke(world.at.pool_count, 2u16);
        poke(world.at.remap_len, 0u64);
        let constants = buffered(7, 0xf003, 0x94, 0x0a, 1);
        let raw_bytes = block(0x40);
        let views = block(0x10);
        let payload = block(0x20);
        lent(raw_bytes, views, 5);
        poke(
            payload,
            [
                0x0102_0304_0506_0708u64,
                0x1112_1314_1516_1718,
                0x2122_2324_2526_2728,
            ],
        );
        poke(constants.init, [payload as u64, 0x11, 0]);
        let (result, events) = ran(&world, Step4bKind::BufferCreate, constants.args(true));
        let place = constants.placed(&world, raw_bytes as u64, 0x20, 0x2_0004);
        let resource_view = DeviceCmd::ConstantBufferView {
            location: raw_bytes as u64,
            size: 0x20,
            handle: views as u64,
        };
        assert_eq!(result, 1);
        assert_eq!(
            events,
            [
                Event::BufferTake {
                    pool: 1,
                    kind: 2,
                    bytes: 21,
                    alignment: 0x10
                },
                Event::Device(world.placer, place),
                Event::Checked(5),
                Event::Handle("view"),
                Event::Device(world.device, resource_view),
            ]
        );
        assert_eq!(peek::<u8>(constants.buffer + buffer_field::POOL), 0x0e);
        assert_eq!(
            peek_words::<5>(constants.buffer + buffer_field::ADDRESS),
            [raw_bytes as u64, PLACED, 0, 0, views as u64]
        );
        assert_eq!(
            peek_words::<3>(raw_bytes),
            [0x0102_0304_0506_0708, 0x1112_1314_1516_1718, 0x28]
        );
        assert_eq!(peek_words::<2>(views), [0, 0]);

        let memory = unsafe { ProcessMemory::new() };
        let earlier = Before {
            pool: 0x0a,
            ..Before::default()
        };
        let forecast = |result| {
            expected(
                &memory,
                &world.at,
                Step4bKind::BufferCreate,
                constants.args(true),
                &earlier,
                result,
            )
        };
        assert_eq!(
            forecast(0xffff_ff01).unwrap().calls,
            [Some(place), Some(resource_view)]
        );
        assert_eq!(
            forecast(0xffff_ff01)
                .unwrap()
                .drift(&memory, "BufferCreate", 1),
            Vec::new()
        );
        assert_eq!(forecast(0xffff_ff00), None);
    }

    #[test]
    fn a_native_buffer_given_its_bytes_takes_none_and_writes_the_view_the_device_leaves_to_it() {
        let world = world(false);
        let given = block(0x40);
        let views = block(0x10);
        lent(0, views, 0);
        let constants = buffered(0x10, 4, 4, 0x18, 0);
        poke(constants.init + buffer_field::INIT_ADDRESS, given as u64);
        poke(constants.init, 0xda7au64);
        poke(constants.buffer + buffer_field::RESOURCE, RESOURCE);
        poke(world.at.remap_base, given as u64);
        assert_eq!(
            ran(&world, Step4bKind::BufferCreate, constants.args(true)),
            (1, vec![Event::Handle("view")])
        );
        assert_eq!(peek::<u8>(constants.buffer + buffer_field::POOL), 0x18);
        assert_eq!(
            peek_words::<5>(constants.buffer + buffer_field::ADDRESS),
            [given as u64, 0, 0, 0, views as u64]
        );
        assert_eq!(
            peek_words::<2>(views),
            [REMAP_TO + 0x10_0000_0000_0000, 0x2_403c_0000_0004]
        );

        let vertices = buffered(0x10, 4, 1, 0x18, 0);
        poke(vertices.init + buffer_field::INIT_ADDRESS, given as u64);
        assert_eq!(
            ran(&world, Step4bKind::BufferCreate, vertices.args(true)),
            (1, Vec::new())
        );
        assert_eq!(
            peek_words::<5>(vertices.buffer + buffer_field::ADDRESS),
            [given as u64, 0, 0, 0, REMAP_TO]
        );
    }

    #[test]
    fn a_native_buffer_that_gets_no_bytes_or_no_place_fails_and_gives_back_only_bytes_it_took() {
        let world = world(true);
        poke(world.at.pool_count, 2u16);
        poke(world.at.remap_len, 0u64);
        let took = Event::BufferTake {
            pool: 1,
            kind: 2,
            bytes: 21,
            alignment: 0x10,
        };
        let starved = buffered(7, 3, 0x94, 0x0a, 1);
        lent(0, 0, 0);
        assert_eq!(
            ran(&world, Step4bKind::BufferCreate, starved.args(false)),
            (0, vec![took])
        );
        assert_eq!(peek::<u8>(starved.buffer + buffer_field::POOL), 0x0a);

        let rejected = buffered(7, 3, 0x94, 0x0a, 1);
        let raw_bytes = block(0x40);
        lent(raw_bytes, 0, -5);
        poke(rejected.buffer + buffer_field::POOL + 1, 0xabu8);
        let place = rejected.placed(&world, raw_bytes as u64, 0x20, 0x2_0004);
        assert_eq!(
            ran(&world, Step4bKind::BufferCreate, rejected.args(false)),
            (
                0,
                vec![
                    took,
                    Event::Device(world.placer, place),
                    Event::Checked(-5),
                    Event::GiveBack {
                        pool: 0xab02,
                        bytes: raw_bytes
                    }
                ]
            )
        );
        assert_eq!(
            peek_words::<5>(rejected.buffer + buffer_field::ADDRESS),
            [0; 5]
        );

        let lent_bytes = buffered(7, 3, 0x94, 0x0a, 1);
        poke(
            lent_bytes.init + buffer_field::INIT_ADDRESS,
            raw_bytes as u64,
        );
        let place = lent_bytes.placed(&world, raw_bytes as u64, 0x20, 0x2_0004);
        assert_eq!(
            ran(&world, Step4bKind::BufferCreate, lent_bytes.args(true)),
            (
                0,
                vec![Event::Device(world.placer, place), Event::Checked(-5)]
            )
        );
    }

    #[test]
    fn the_title_addresses_are_the_image_base_plus_each_rva() {
        let base = 0x1_4000_0000;
        let location = Addresses::from_image(base);
        assert_eq!(
            [
                location.device,
                location.sampler_distance,
                location.ring_gpu_base,
                location.ring_address_base,
                location.ring_base,
                location.default_views
            ],
            [
                0x1_4875_9d00,
                0x1_475e_7010,
                0x1_475d_f138,
                0x1_475d_f140,
                0x1_475d_f1b8,
                0x1_475e_7540
            ]
        );
        assert_eq!(
            [
                location.placing_device,
                location.remap_base,
                location.remap_len,
                location.remap_to,
                location.buffer_samples,
                location.format_bits,
                location.format_layouts
            ],
            [
                0x1_475d_f048,
                0x1_49e1_dac0,
                0x1_49e1_dac8,
                0x1_49e1_dad0,
                0x1_4615_c080,
                0x1_461e_d5b8,
                0x1_461e_db9c
            ]
        );
        assert_eq!(
            [location.resource_iid, location.pool_count],
            [0x1_463f_a690, 0x1_4a94_3ab8]
        );
        let title = unsafe { Step4bTitle::from_image(base) };
        assert_eq!(
            [
                title.rtv_handle as usize,
                title.dsv_handle as usize,
                title.gfx_ring_take as usize,
                title.compute_ring_take as usize,
                title.gfx_keep_cbv as usize,
                title.compute_keep_cbv as usize,
                title.view_from_info as usize,
            ],
            [
                0x1_40cc_2a60,
                0x1_414a_6a30,
                0x1_44d9_f3e0,
                0x1_44e3_2420,
                0x1_4000_6b10,
                0x1_4004_c8a0,
                0x1_44ec_c510
            ]
        );
        assert_eq!(
            [
                title.gfx_keep_srv as usize,
                title.compute_keep_srv as usize,
                title.buffer_take as usize,
                title.buffer_give_back as usize,
                title.check_result as usize,
                title.view_handle as usize,
            ],
            [
                0x1_4000_4430,
                0x1_4003_1190,
                0x1_4247_4690,
                0x1_4010_86b0,
                0x1_44e9_b660,
                0x1_4006_de60
            ]
        );
    }

    const LONGEST_DISPLACED: usize = 10;

    fn with_function_table(picture: &[u8]) -> Vec<u8> {
        const PE_AT: usize = 0x80;
        const PE64_AT: usize = PE_AT + 24;
        const EXCEPTION_DIRECTORY_AT: usize = PE64_AT + 112 + 8 * 3;
        const TABLE_AT: usize = 0x1000;
        const ROW: usize = 12;

        let mut picture = picture.to_vec();
        let mut put = |location: usize, raw_bytes: &[u8]| {
            picture[location..location + raw_bytes.len()].copy_from_slice(raw_bytes)
        };
        put(0, b"MZ");
        put(0x3c, &(PE_AT as u32).to_le_bytes());
        put(PE_AT, b"PE\0\0");
        put(PE64_AT, &0x20bu16.to_le_bytes());
        put(EXCEPTION_DIRECTORY_AT, &(TABLE_AT as u32).to_le_bytes());
        put(
            EXCEPTION_DIRECTORY_AT + 4,
            &((ROW * NATIVE_TARGETS.len()) as u32).to_le_bytes(),
        );
        for (index, target) in NATIVE_TARGETS.iter().enumerate() {
            let begin = target.baked.rva as u32;
            put(TABLE_AT + ROW * index, &begin.to_le_bytes());
            put(
                TABLE_AT + ROW * index + 4,
                &(begin + PROLOGUE_LEN as u32).to_le_bytes(),
            );
        }
        picture
    }

    #[cfg(windows)]
    #[test]
    fn apply_wraps_the_entries_in_check_mode_and_detours_them_only_in_native_mode_with_a_bridge() {
        use SgaStep4Mode::{Check, Native, Off};

        let total = NATIVE_TARGETS.len();
        let finish = NATIVE_TARGETS
            .iter()
            .map(|target| target.baked.rva)
            .max()
            .unwrap();
        let mut pristine = vec![0u8; finish + PROLOGUE_LEN];
        for target in &NATIVE_TARGETS {
            pristine[target.baked.rva..target.baked.rva + PROLOGUE_LEN]
                .copy_from_slice(&target.baked.prologue);
        }
        let mut picture = pristine.clone();
        let (base, size) = (picture.as_mut_ptr() as usize, picture.len());
        let run = |chosen_mode, bridge| unsafe { apply(chosen_mode, base, size, bridge) };
        let bridge = Some(BRIDGE);
        let checked = Report {
            verified: total,
            ..Report::default()
        };

        assert_eq!(
            run(Off, bridge),
            Report {
                mode: Off,
                ..Report::default()
            }
        );
        assert_eq!(
            run(Check, bridge),
            Report {
                mode: Check,
                refused: total,
                ..checked
            }
        );
        assert_eq!(
            run(Native, None),
            Report {
                mode: Native,
                ..checked
            }
        );
        assert!(picture == pristine);

        let mut tabled = with_function_table(&pristine);
        let wrapped = unsafe { apply(Check, tabled.as_mut_ptr() as usize, tabled.len(), bridge) };
        assert_eq!(
            wrapped,
            Report {
                mode: Check,
                installed: total,
                ..checked
            }
        );
        for target in &NATIVE_TARGETS {
            let location = target.baked.rva;
            assert_eq!(tabled[location], 0xe9);
            assert_eq!(
                tabled[location + LONGEST_DISPLACED..location + PROLOGUE_LEN],
                pristine[location + LONGEST_DISPLACED..location + PROLOGUE_LEN]
            );
        }

        picture[title_rva::DSV_CREATE + 7] ^= 0xff;
        assert_eq!(
            run(Native, bridge),
            Report {
                mode: Native,
                verified: total - 1,
                mismatched: 1,
                ..Report::default()
            }
        );
        picture[title_rva::DSV_CREATE + 7] ^= 0xff;
        assert!(picture == pristine);

        assert_eq!(
            run(Native, bridge),
            Report {
                mode: Native,
                installed: total,
                ..checked
            }
        );
        let mut expected = pristine.clone();
        for target in &NATIVE_TARGETS {
            let location = target.baked.rva;
            assert_eq!(picture[location], 0xe9);
            let relative =
                i32::from_le_bytes(picture[location + 1..location + 5].try_into().unwrap());
            let stub = (base + location + 5).wrapping_add_signed(relative as isize);
            let live_stub = unsafe { std::slice::from_raw_parts(stub as *const u8, 14) };
            assert_eq!(
                live_stub,
                crate::tail_jump_stub(native_entry(location).unwrap())
            );
            expected[location..location + 5].copy_from_slice(&picture[location..location + 5]);
        }
        assert!(picture == expected);
        assert_eq!(
            run(Native, bridge),
            Report {
                mode: Native,
                verified: 0,
                mismatched: total,
                ..Report::default()
            }
        );
        assert!(picture == expected);
    }
}
