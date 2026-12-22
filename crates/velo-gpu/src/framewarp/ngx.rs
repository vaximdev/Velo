//! The opt-in NGX Frame Warp provider. The native backend owns HUD compositing.
use crate::dlss;
use crate::dlss::Ngx;
use crate::host;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use windows::{
    Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_FORMAT},
    core::Interface,
};

use super::{READ, UAV, pose, texture, transition};
use crate::dlss::{Map, Params, result_text, succeeded};

const NGX_FEATURE_LATEWARP: i32 = 15;

pub(super) struct NgxLatewarpBackend {
    handle: usize,
    params: usize,
    retired: Vec<(usize, usize)>,
    output: ID3D12Resource,
    retired_outputs: Vec<ID3D12Resource>,
    size: [u32; 2],
    made_size: [u32; 2],
    format: DXGI_FORMAT,
    cameras: Box<pose::NgxCameras>,
    retried: bool,
    failed: bool,
    frame: u32,
}

impl NgxLatewarpBackend {
    pub fn new(size: [u32; 2], format: DXGI_FORMAT) -> Option<Self> {
        if dlss::ngx().is_none() {
            tracing::warn!(
                "NGX frame warp unavailable on the initialized device; using native frame warp"
            );
            return None;
        }
        Some(Self {
            handle: 0,
            params: 0,
            retired: Vec::new(),
            output: texture(size, format, true, UAV)?,
            retired_outputs: Vec::new(),
            size,
            made_size: [0, 0],
            format,
            cameras: Box::new([pose::IDENTITY; 4]),
            retried: false,
            failed: false,
            frame: 0,
        })
    }

    pub fn output(&self) -> &ID3D12Resource {
        &self.output
    }

    /// Parks any live `(handle, params)` pair so `ngx.release` / `ngx.destroy`
    /// never execute while an open command list or in-flight `PresentQueue`
    /// sub-frame still references the feature's internal D3D12 resources.
    fn park_handle(&mut self) {
        let raw_handle = mem::replace(&mut self.handle, 0);
        let parameters = mem::replace(&mut self.params, 0);
        if raw_handle != 0 || parameters != 0 {
            self.retired.push((raw_handle, parameters));
        }
        self.made_size = [0, 0];
    }

    fn destroy_pair(ngx: &Ngx, raw_handle: usize, parameters: usize) {
        if raw_handle != 0 {
            // SAFETY: called under the NGX lock during Drop after the owning presenter drained all GPU queues.
            unsafe {
                (ngx.release)(raw_handle as *mut c_void);
            }
        }
        if parameters != 0 {
            // SAFETY: paired parameter map allocated by `ngx.allocate`.
            unsafe {
                (ngx.destroy)(parameters as *mut Params);
            }
        }
    }

    fn make(&mut self, list: &ID3D12GraphicsCommandList, ngx: &Ngx) -> bool {
        self.park_handle();
        let mut parameters: *mut Params = ptr::null_mut();
        // SAFETY: allocations and feature creation take place under the NGX lock.
        let allocated = unsafe { (ngx.allocate)(&mut parameters) };
        if !succeeded(allocated) || parameters.is_null() {
            return false;
        }
        let mapping = Map {
            params: parameters,
            layout: ngx.layout,
        };
        mapping.set_u32(c"Latewarp.Output.Width", self.size[0]);
        mapping.set_u32(c"Latewarp.Output.Height", self.size[1]);
        let mut raw_handle: *mut c_void = ptr::null_mut();
        let code = unsafe {
            (ngx.create)(
                list.as_raw(),
                NGX_FEATURE_LATEWARP,
                parameters,
                &mut raw_handle,
            )
        };
        if !succeeded(code) || raw_handle.is_null() {
            tracing::warn!(result = %result_text(code), "NGX frame warp creation failed; using native frame warp");
            unsafe { (ngx.destroy)(parameters) };
            return false;
        }
        self.handle = raw_handle as usize;
        self.params = parameters as usize;
        self.made_size = self.size;
        true
    }

    fn populate_params(
        &mut self,
        ngx: &Ngx,
        source: &ID3D12Resource,
        depth: &ID3D12Resource,
        cameras: &pose::NgxCameras,
        render: [u32; 2],
        inverted: bool,
    ) -> Map {
        *self.cameras = *cameras;
        let mapping = Map {
            params: self.params as *mut Params,
            layout: ngx.layout,
        };
        mapping.set_resource(c"Latewarp.HudlessColor", source.as_raw());
        mapping.set_resource(c"Latewarp.Backbuffer", source.as_raw());
        mapping.set_resource(c"Depth", depth.as_raw());
        mapping.set_resource(c"Output", self.output.as_raw());
        // Null out `Latewarp.MatrixBuffer` and pass the 4 CPU row-major camera matrices
        // (`WorldToViewMatrix`, `ViewToClipMatrix`, `PrevRenderedWorldToViewMatrix`,
        // `PrevRenderedViewToClipMatrix`) to unlock NVIDIA's <2 deg 1-pass Gather kernel.
        mapping.set_resource(c"Latewarp.MatrixBuffer", ptr::null_mut());
        mapping.set_resource(c"Latewarp.UIColorAlpha", ptr::null_mut());
        mapping.set_resource(c"MotionVectors", ptr::null_mut());
        mapping.set_resource(c"Latewarp.NoWarpMask", ptr::null_mut());

        mapping.set_pointer(
            c"Latewarp.WorldToViewMatrix",
            self.cameras[0].as_ptr().cast(),
        );
        mapping.set_pointer(
            c"Latewarp.ViewToClipMatrix",
            self.cameras[1].as_ptr().cast(),
        );
        mapping.set_pointer(
            c"Latewarp.PrevRenderedWorldToViewMatrix",
            self.cameras[2].as_ptr().cast(),
        );
        mapping.set_pointer(
            c"Latewarp.PrevRenderedViewToClipMatrix",
            self.cameras[3].as_ptr().cast(),
        );

        // Color, Depth, and Output subrects.
        mapping.set_u32(c"Latewarp.HudlessColor.Subrect.Base.X", 0);
        mapping.set_u32(c"Latewarp.HudlessColor.Subrect.Base.Y", 0);
        mapping.set_u32(c"Latewarp.HudlessColor.Subrect.Width", self.size[0]);
        mapping.set_u32(c"Latewarp.HudlessColor.Subrect.Height", self.size[1]);
        mapping.set_u32(c"Latewarp.Backbuffer.Subrect.Base.X", 0);
        mapping.set_u32(c"Latewarp.Backbuffer.Subrect.Base.Y", 0);
        mapping.set_u32(c"Latewarp.Backbuffer.Subrect.Width", self.size[0]);
        mapping.set_u32(c"Latewarp.Backbuffer.Subrect.Height", self.size[1]);

        mapping.set_u32(c"Latewarp.Depth.Subrect.Base.X", 0);
        mapping.set_u32(c"Latewarp.Depth.Subrect.Base.Y", 0);
        mapping.set_u32(c"Latewarp.Depth.Subrect.Width", render[0]);
        mapping.set_u32(c"Latewarp.Depth.Subrect.Height", render[1]);

        mapping.set_u32(c"Latewarp.Output.Subrect.Base.X", 0);
        mapping.set_u32(c"Latewarp.Output.Subrect.Base.Y", 0);
        mapping.set_u32(c"Latewarp.Output.Subrect.Width", self.size[0]);
        mapping.set_u32(c"Latewarp.Output.Subrect.Height", self.size[1]);

        mapping.set_i32(c"Latewarp.DepthInverted", i32::from(inverted));
        mapping.set_i32(c"Latewarp.IsRenderedFrame", 0);
        mapping.set_u32(c"Latewarp.EvalFlags", 0);
        mapping.set_u32(c"Latewarp.UsePremultiplyUIAlpha", 0);
        self.frame = self.frame.wrapping_add(1);
        mapping.set_u32(c"Latewarp.FrameID", self.frame);
        mapping
    }

    #[allow(clippy::too_many_arguments)]
    pub fn evaluate(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        source: &ID3D12Resource,
        depth: &ID3D12Resource,
        cameras: &pose::NgxCameras,
        output_size: [u32; 2],
        render: [u32; 2],
        inverted: bool,
    ) -> bool {
        if self.failed {
            return false;
        }
        let Some(ngx) = dlss::ngx() else {
            return false;
        };
        let _guard = dlss::lock();
        if output_size != self.size {
            self.park_handle();
            let Some(resized) = texture(output_size, self.format, true, UAV) else {
                self.failed = true;
                return false;
            };
            let old_out = mem::replace(&mut self.output, resized);
            self.retired_outputs.push(old_out);
            self.size = output_size;
            self.retried = false;
        }
        if (self.handle == 0 || self.made_size != self.size) && !self.make(list, ngx) {
            self.failed = true;
            return false;
        }
        let mapping = self.populate_params(ngx, source, depth, cameras, render, inverted);
        // SAFETY: live resources in the provider's expected states and heap-pinned CPU camera matrices.
        let mut result = unsafe {
            (ngx.evaluate)(
                list.as_raw(),
                self.handle as *const c_void,
                mapping.params,
                ptr::null(),
            )
        };
        if !succeeded(result) && !self.retried {
            self.retried = true;
            tracing::warn!(
                result = %result_text(result),
                "NGX frame warp transient evaluation error; recreating feature handle once"
            );
            if self.make(list, ngx) {
                let retry_map = self.populate_params(ngx, source, depth, cameras, render, inverted);
                result = unsafe {
                    (ngx.evaluate)(
                        list.as_raw(),
                        self.handle as *const c_void,
                        retry_map.params,
                        ptr::null(),
                    )
                };
            }
        }
        if !succeeded(result) {
            tracing::warn!(result = %result_text(result), "NGX frame warp evaluation failed; using native frame warp");
            self.failed = true;
            return false;
        }
        self.retried = false;
        // SAFETY: the native compositor reads this output next on the same list.
        unsafe { list.ResourceBarrier(&[transition(&self.output, UAV, READ)]) };
        true
    }
}

impl Drop for NgxLatewarpBackend {
    fn drop(&mut self) {
        self.park_handle();
        if self.retired.is_empty() {
            return;
        }
        let device_healthy = host::host()
            .is_none_or(|value| unsafe { value.device.GetDeviceRemovedReason() }.is_ok());
        if device_healthy && let Some(ngx) = dlss::ngx() {
            let _guard = dlss::lock();
            for (raw_handle, parameters) in self.retired.drain(..) {
                Self::destroy_pair(ngx, raw_handle, parameters);
            }
        } else {
            self.retired.clear();
        }
    }
}
