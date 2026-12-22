use super::state;
use crate::host;
use std::array;
use std::collections::VecDeque;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::host::{HostList, QueueFence, transition};

use super::energy::{WriteView, check_extent, check_texture};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Camera {
    pub world_to_view: [[f32; 4]; 4],
    pub view_to_world: [[f32; 4]; 4],
    pub position: [f32; 3],
    pub projection: [[f32; 4]; 4],
    pub jitter: [f32; 2],
}

impl Camera {
    /// Used for the host guide interface when recording leads the trace. The GPU
    /// distance pass reads its actual rotation and projection from the stamped trace.
    pub(crate) fn from_lh([world_to_view, projection]: [[[f32; 4]; 4]; 2]) -> Self {
        let mut position = [0.0; 3];
        for (axis, location) in position.iter_mut().enumerate() {
            *location = -(0..3)
                .map(|index| world_to_view[3][index] * world_to_view[axis][index])
                .sum::<f32>();
        }
        let mut world_to_view = world_to_view;
        world_to_view[3] = [0.0, 0.0, 0.0, 1.0];
        for table_row in &mut world_to_view[..3] {
            table_row[2] = -table_row[2];
        }
        let view_to_world = array::from_fn(|r| array::from_fn(|c| world_to_view[c][r]));
        let mut projection = projection;
        for element in &mut projection[2] {
            *element = -*element;
        }
        Self {
            world_to_view,
            view_to_world,
            position,
            projection,
            jitter: [0.0; 2],
        }
    }

    pub(in crate::rrraw) fn of_bytes(raw_bytes: &[u8; 480]) -> Option<Self> {
        let data_word = |location: usize| {
            let i = location * 4;
            f32::from_bits(u32::from_le_bytes([
                raw_bytes[i],
                raw_bytes[i + 1],
                raw_bytes[i + 2],
                raw_bytes[i + 3],
            ]))
        };
        let matrix =
            |location| array::from_fn(|r| array::from_fn(|c| data_word(location + r * 4 + c)));
        let world_to_view: [[f32; 4]; 4] = matrix(0);
        let view_to_world: [[f32; 4]; 4] = matrix(32);
        let mut projection: [[f32; 4]; 4] = matrix(16);
        // The trace CBV holds the world-origin offset. Its negation is the eye
        // used by the viewport camera and by NGX.
        let position =
            [data_word(48), data_word(49), data_word(50)].map(|displacement| -displacement);
        let rotation = (0..3).all(|index| {
            world_to_view[index][3] == 0.0
                && view_to_world[index][3] == 0.0
                && (0..3).all(|this_index| {
                    let dot = (0..3)
                        .map(|item| world_to_view[index][item] * world_to_view[this_index][item])
                        .sum::<f32>();
                    (dot - f32::from(u8::from(index == this_index))).abs() < 1e-3
                        && (world_to_view[index][this_index] - view_to_world[this_index][index])
                            .abs()
                            < 1e-4
                })
        });
        if !rotation
            || world_to_view[3] != [0.0, 0.0, 0.0, 1.0]
            || view_to_world[3] != [0.0, 0.0, 0.0, 1.0]
            || !position
                .iter()
                .chain(projection.iter().flatten())
                .all(|item| item.is_finite())
            || projection[0][0] <= 0.0
            || projection[1][1] <= 0.0
            || projection[2][3] != -1.0
            || projection[3][3] != 0.0
            || projection[3][2] <= 0.0
        {
            return None;
        }
        let jitter = [projection[2][0], projection[2][1]];
        projection[2][0] = 0.0;
        projection[2][1] = 0.0;
        Some(Self {
            world_to_view,
            view_to_world,
            position,
            projection,
            jitter,
        })
    }

    pub(crate) fn jitter_pixels(self, render: [u32; 2]) -> [f32; 2] {
        [
            self.jitter[0] * render[0] as f32 * -0.5,
            self.jitter[1] * render[1] as f32 * 0.5,
        ]
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct View {
    pub frame: u64,
    pub depth_serial: u64,
    pub render: [u32; 2],
}

impl View {
    pub(crate) fn from_drawn_viewport(
        frame: u64,
        depth_serial: u64,
        viewport: [f32; 2],
    ) -> Result<Self, &'static str> {
        if !viewport
            .iter()
            .all(|this_viewport| this_viewport.is_finite() && *this_viewport > 0.0)
        {
            return Err("raw reflection trace viewport is invalid");
        }
        let render = viewport.map(|this_viewport| this_viewport.round() as u32);
        check_extent(render)?;
        Ok(Self {
            frame,
            depth_serial,
            render,
        })
    }
}

#[derive(Clone)]
pub(crate) struct Matched {
    pub distance: ID3D12Resource,
    pub owners: ID3D12Resource,
    pub grid: [u32; 2],
    pub camera: Camera,
    pub(super) view: View,
    pub(super) stamp: ID3D12Resource,
    pub(super) clock: ID3D12Resource,
}

pub(super) const BOOT_STAMP_BYTES: u64 = 84;

pub(super) fn boot_stamp(device: &ID3D12Device) -> Result<ID3D12Resource, &'static str> {
    make_buffer(
        device,
        BOOT_STAMP_BYTES,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    )
}

pub(super) fn clock() -> Result<ID3D12Resource, &'static str> {
    Ok(timeline()?.clock.clone())
}

pub(super) fn mark_boot(
    host_list: &HostList,
    timestamp: &ID3D12Resource,
    clock: &ID3D12Resource,
    camera: Camera,
    resource_view: View,
    fault: bool,
) -> Result<(), &'static str> {
    let native = list2(&host_list.list)?;
    mark_boot_on(&native, timestamp, clock, camera, resource_view, fault);
    host_list.keep(timestamp);
    host_list.keep(clock);
    host_list.mark_work();
    Ok(())
}

pub(super) fn mark_boot_on(
    native: &ID3D12GraphicsCommandList2,
    timestamp: &ID3D12Resource,
    clock: &ID3D12Resource,
    camera: Camera,
    resource_view: View,
    fault: bool,
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let destination = D3D12_RESOURCE_STATE_COPY_DEST;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let [x, y] = camera.jitter_pixels(resource_view.render).map(f32::to_bits);
    let mut payload = [0; 16];
    for (table_row, axis) in camera.view_to_world[..3].iter().enumerate() {
        payload[table_row * 4..table_row * 4 + 3]
            .copy_from_slice(&[axis[0], axis[1], axis[2]].map(f32::to_bits));
    }
    payload[3] = camera.projection[0][0].to_bits();
    payload[7] = camera.projection[1][1].to_bits();
    payload[11] = camera.projection[3][2].to_bits();
    payload[12] = camera.projection[2][2].to_bits();
    unsafe { native.ResourceBarrier(&[transition(timestamp, common, destination)]) };
    unsafe {
        native.ResourceBarrier(&[transition(clock, common, source)]);
        native.CopyBufferRegion(timestamp, 0, clock, 0, 4);
        native.CopyBufferRegion(timestamp, 16, clock, 0, 4);
        native.ResourceBarrier(&[transition(clock, source, common)]);
    }
    write(native, timestamp, 4, [u32::from(!fault), x, y]);
    write(native, timestamp, 20, payload);
    unsafe { native.ResourceBarrier(&[transition(timestamp, destination, common)]) };
}

struct Route {
    view: View,
    grid: [u32; 2],
    distance: ID3D12Resource,
    owners: ID3D12Resource,
    camera: Camera,
    stamp: ID3D12Resource,
    stale: bool,
}

pub(super) struct Timeline {
    pub(super) clock: ID3D12Resource,
    routes: Mutex<VecDeque<Route>>,
}

fn prune(routes: &mut VecDeque<Route>, frame: u64) {
    routes.retain(|route| frame.saturating_sub(route.view.frame) <= 8);
}

static TIMELINE: OnceLock<Result<Timeline, &'static str>> = OnceLock::new();
static STAMP_MISMATCHES: AtomicU64 = AtomicU64::new(0);

const MISMATCH_SLOTS: usize = 8;
static MISMATCH: OnceLock<Result<MismatchRing, &'static str>> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stamp {
    Matched,
    Mismatched,
}

#[derive(Clone, Copy)]
enum Slot {
    Free,
    Recording(Option<u64>),
    Submitted { serial: u64, fence: QueueFence },
    Lost(u64),
}

pub(super) struct MismatchRing {
    output: ID3D12Resource,
    readback: ID3D12Resource,
    slots: Mutex<[Slot; MISMATCH_SLOTS]>,
    count: AtomicU64,
}

impl MismatchRing {
    pub(super) fn new(device: &ID3D12Device) -> Result<Self, &'static str> {
        let raw_bytes = (MISMATCH_SLOTS as u64) * 4;
        let output = make_buffer(
            device,
            raw_bytes,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let readback = make_buffer(
            device,
            raw_bytes,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        Ok(Self {
            output,
            readback,
            slots: Mutex::new([Slot::Free; MISMATCH_SLOTS]),
            count: AtomicU64::new(0),
        })
    }

    pub(super) fn acquire(&self) -> Result<MismatchSlot<'_>, &'static str> {
        let mut slots = self.slots.lock().unwrap_or_else(|error| error.into_inner());
        let (index, current_state) = slots
            .iter_mut()
            .enumerate()
            .find(|(_, s)| matches!(s, Slot::Free))
            .ok_or("raw reflection stamp readback ring is full")?;
        *current_state = Slot::Recording(None);
        Ok(MismatchSlot {
            ring: self,
            index,
            submitted: false,
        })
    }

    pub(super) fn poll(
        &self,
        completed: impl Fn(usize) -> u64,
    ) -> Result<Option<(u64, Stamp)>, (u64, &'static str)> {
        self.poll_with(completed, |index| self.mismatched(index))
    }

    fn poll_with(
        &self,
        completed: impl Fn(usize) -> u64,
        mismatched: impl Fn(usize) -> Result<bool, &'static str>,
    ) -> Result<Option<(u64, Stamp)>, (u64, &'static str)> {
        let mut slots = self.slots.lock().unwrap_or_else(|error| error.into_inner());
        for (index, slot) in slots.iter_mut().enumerate() {
            let (serial, timestamp) = match *slot {
                Slot::Lost(serial) => (serial, Stamp::Mismatched),
                Slot::Submitted { serial, fence } => {
                    let finished = completed(fence.queue);
                    if finished == u64::MAX {
                        *slot = Slot::Free;
                        return Err((serial, "raw reflection stamp readback device was removed"));
                    }
                    if finished < fence.value {
                        continue;
                    }
                    *slot = Slot::Free;
                    let mismatched = mismatched(index).map_err(|reason| (serial, reason))?;
                    (
                        serial,
                        if mismatched {
                            Stamp::Mismatched
                        } else {
                            Stamp::Matched
                        },
                    )
                }
                _ => continue,
            };
            *slot = Slot::Free;
            if timestamp == Stamp::Mismatched {
                self.count.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(Some((serial, timestamp)));
        }
        Ok(None)
    }

    fn mismatched(&self, index: usize) -> Result<bool, &'static str> {
        let span = D3D12_RANGE {
            Begin: index * 4,
            End: (index + 1) * 4,
        };
        let mut mapped = ptr::null_mut();
        unsafe { self.readback.Map(0, Some(&span), Some(&mut mapped)) }
            .map_err(|_| "raw reflection stamp mismatch readback map failed")?;
        let result = if mapped.is_null() {
            Err("raw reflection stamp mismatch readback map returned no data")
        } else {
            Ok(unsafe { *mapped.cast::<u32>().add(index) } & 1 != 0)
        };
        unsafe { self.readback.Unmap(0, Some(&D3D12_RANGE::default())) };
        result
    }
}

pub(super) struct MismatchSlot<'a> {
    ring: &'a MismatchRing,
    index: usize,
    submitted: bool,
}

impl<'a> MismatchSlot<'a> {
    pub(super) fn view(&self) -> WriteView<'a> {
        WriteView::buffer(&self.ring.output, self.index as u64, 1)
    }

    fn copy(&self, list: &ID3D12GraphicsCommandList) {
        let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
        let displacement = self.index as u64 * 4;
        let output = &self.ring.output;
        unsafe {
            list.ResourceBarrier(&[transition(output, uav, source)]);
            list.CopyBufferRegion(&self.ring.readback, displacement, output, displacement, 4);
            list.ResourceBarrier(&[transition(output, source, uav)]);
        }
    }

    fn submitted(mut self, serial: u64, fence: QueueFence) {
        self.submitted = true;
        self.ring
            .slots
            .lock()
            .unwrap_or_else(|error| error.into_inner())[self.index] =
            Slot::Submitted { serial, fence };
    }

    pub(super) fn finish(
        self,
        list: &ID3D12GraphicsCommandList,
        serial: u64,
    ) -> impl FnOnce(QueueFence) + Send + use<'a> {
        self.copy(list);
        self.ring
            .slots
            .lock()
            .unwrap_or_else(|error| error.into_inner())[self.index] = Slot::Recording(Some(serial));
        move |fence| self.submitted(state::submitted_stamp_serial(serial), fence)
    }
}

impl Drop for MismatchSlot<'_> {
    fn drop(&mut self) {
        if self.submitted {
            return;
        }
        let mut slots = self
            .ring
            .slots
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Slot::Recording(serial) = slots[self.index] {
            slots[self.index] = serial.map_or(Slot::Free, Slot::Lost);
        }
    }
}

pub(super) fn mismatch_ring() -> Result<&'static MismatchRing, &'static str> {
    let host = host::host().ok_or("no host device for raw reflection stamp feedback")?;
    MISMATCH
        .get_or_init(|| MismatchRing::new(&host.device))
        .as_ref()
        .map_err(|&reason| reason)
}

pub(crate) fn poll_stamp() -> Result<Option<(u64, Stamp)>, (u64, &'static str)> {
    match MISMATCH.get() {
        Some(Ok(ring)) => ring.poll(host::capture_completed),
        _ => Ok(None),
    }
}

/// Counts mismatches and lost readbacks reported by polling.
pub(crate) fn gpu_stamp_mismatches() -> u64 {
    match MISMATCH.get() {
        Some(Ok(ring)) => ring.count.load(Ordering::Relaxed),
        _ => 0,
    }
}

fn timeline() -> Result<&'static Timeline, &'static str> {
    if let Some(timeline) = TIMELINE.get() {
        return timeline.as_ref().map_err(|&reason| reason);
    }
    let host = host::host().ok_or("no host device for raw reflection clock")?;
    TIMELINE
        .get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
            let supported = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS3,
                    ptr::from_mut(&mut options).cast(),
                    mem::size_of_val(&options) as u32,
                )
            }
            .is_ok()
                && options
                    .WriteBufferImmediateSupportFlags
                    .contains(D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT);
            if !supported {
                return Err("raw reflection clock requires direct WriteBufferImmediate support");
            }
            let clock = buffer(&host.device)?;
            Ok(Timeline {
                clock,
                routes: Mutex::new(VecDeque::new()),
            })
        })
        .as_ref()
        .map_err(|&reason| reason)
}

pub(crate) fn prepare() -> Result<(), &'static str> {
    timeline().map(|_| ())
}

pub(super) fn buffer(device: &ID3D12Device) -> Result<ID3D12Resource, &'static str> {
    make_buffer(
        device,
        20,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COMMON,
    )
}

pub(super) fn make_buffer(
    device: &ID3D12Device,
    raw_bytes: u64,
    heap: D3D12_HEAP_TYPE,
    flag_bits: D3D12_RESOURCE_FLAGS,
    current_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, &'static str> {
    let descriptor = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: raw_bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flag_bits,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap,
        ..Default::default()
    };
    let mut resource = None;
    unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &descriptor,
            current_state,
            None,
            &mut resource,
        )
    }
    .map_err(|_| "raw reflection stamp buffer creation failed")?;
    resource.ok_or("raw reflection stamp buffer creation returned no resource")
}

fn write<const N: usize>(
    list2: &ID3D12GraphicsCommandList2,
    target: &ID3D12Resource,
    displacement: u64,
    data_words: [u32; N],
) {
    let address = unsafe { target.GetGPUVirtualAddress() } + displacement;
    let writes: [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER; N] =
        array::from_fn(|i| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: address + (i as u64) * 4,
            Value: data_words[i],
        });
    unsafe { list2.WriteBufferImmediate(N as u32, writes.as_ptr(), None) };
}

pub(super) fn list2(
    list: &ID3D12GraphicsCommandList,
) -> Result<ID3D12GraphicsCommandList2, &'static str> {
    if unsafe { list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return Err("raw reflection stamp requires direct-queue ordering");
    }
    list.cast()
        .map_err(|_| "raw reflection stamp requires WriteBufferImmediate")
}

pub(super) fn present_on(
    list2: &ID3D12GraphicsCommandList2,
    clock: &ID3D12Resource,
    next_frame: u64,
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let destination = D3D12_RESOURCE_STATE_COPY_DEST;
    unsafe { list2.ResourceBarrier(&[transition(clock, common, destination)]) };
    write(list2, clock, 0, [next_frame as u32]);
    unsafe { list2.ResourceBarrier(&[transition(clock, destination, common)]) };
}

/// Publishes the frame that will consume the clock on the direct queue.
pub(crate) fn present(host_list: &HostList, next_frame: u64) -> Result<(), &'static str> {
    let timeline = timeline()?;
    present_on(&list2(&host_list.list)?, &timeline.clock, next_frame);
    prune(
        &mut timeline
            .routes
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
        next_frame,
    );
    host_list.mark_work();
    host_list.keep(&timeline.clock);
    Ok(())
}

pub(super) fn mark_on(
    list2: &ID3D12GraphicsCommandList2,
    timestamp: &ID3D12Resource,
    clock: &ID3D12Resource,
    jitter: [f32; 2],
    expected_frame: u64,
    stale_frame: Option<u32>,
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let destination = D3D12_RESOURCE_STATE_COPY_DEST;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    unsafe { list2.ResourceBarrier(&[transition(timestamp, common, destination)]) };
    let [x, y] = jitter.map(f32::to_bits);
    if let Some(frame) = stale_frame {
        write(list2, timestamp, 0, [frame, 1, x, y, expected_frame as u32]);
    } else {
        unsafe {
            list2.ResourceBarrier(&[transition(clock, common, source)]);
            list2.CopyBufferRegion(timestamp, 0, clock, 0, 4);
            list2.ResourceBarrier(&[transition(clock, source, common)]);
        }
        write(list2, timestamp, 4, [1, x, y, expected_frame as u32]);
    }
    unsafe { list2.ResourceBarrier(&[transition(timestamp, destination, common)]) };
}

/// Pass the consuming frame in `view.frame`. Its prepass can be recorded before the preceding present, when `presented() + 1` still names the preceding frame.
pub(crate) fn note(
    host_list: &HostList,
    resource_view: View,
    grid: [u32; 2],
    distance: &ID3D12Resource,
    owners: &ID3D12Resource,
    constants: &[u8; 480],
    force_stale_stamp: bool,
) -> Result<(), &'static str> {
    let native = list2(&host_list.list)?;
    let timeline = timeline()?;
    let timestamp = note_on(
        &native,
        timeline,
        resource_view,
        grid,
        distance,
        owners,
        constants,
        force_stale_stamp,
    )?;
    host_list.mark_work();
    host_list.keep(&timestamp);
    host_list.keep(&timeline.clock);
    Ok(())
}

pub(super) fn note_on(
    native: &ID3D12GraphicsCommandList2,
    timeline: &Timeline,
    resource_view: View,
    grid: [u32; 2],
    distance: &ID3D12Resource,
    owners: &ID3D12Resource,
    constants: &[u8; 480],
    force_stale_stamp: bool,
) -> Result<ID3D12Resource, &'static str> {
    check_extent(resource_view.render)?;
    if resource_view.depth_serial == 0
        || (grid != resource_view.render
            && grid
                != resource_view
                    .render
                    .map(|this_render| this_render.div_ceil(2)))
    {
        return Err("raw reflection trace has an invalid route or grid");
    }
    check_texture(distance, grid, DXGI_FORMAT_R16G16_FLOAT)?;
    check_texture(owners, grid, DXGI_FORMAT_R32_UINT)?;
    let camera = Camera::of_bytes(constants).ok_or("raw reflection trace camera is invalid")?;
    let mut routes = timeline
        .routes
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    prune(&mut routes, resource_view.frame);
    let same_resources = |route: &Route| route.distance == *distance && route.owners == *owners;
    let timestamp = if let Some(known) = routes.iter().rev().find(|route| same_resources(route)) {
        known.stamp.clone()
    } else {
        let mut device = None;
        unsafe { distance.GetDevice(&mut device) }
            .map_err(|_| "raw reflection trace has no device")?;
        make_buffer(
            &device.ok_or("raw reflection trace has no device")?,
            20,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        )?
    };
    routes.retain(|route| {
        !(route.view == resource_view && route.camera == camera && same_resources(route))
    });
    if routes.len() >= 32 {
        return Err("raw reflection trace route ring is full");
    }
    let jitter = camera.jitter_pixels(resource_view.render);
    let stale_frame = force_stale_stamp.then_some(resource_view.frame.wrapping_sub(1) as u32);
    mark_on(
        native,
        &timestamp,
        &timeline.clock,
        jitter,
        resource_view.frame,
        stale_frame,
    );
    routes.push_back(Route {
        view: resource_view,
        grid,
        distance: distance.clone(),
        owners: owners.clone(),
        camera,
        stamp: timestamp.clone(),
        stale: force_stale_stamp,
    });
    Ok(timestamp)
}

pub(crate) fn jitter_matches(first: [f32; 2], second: [f32; 2]) -> bool {
    (first[0] - second[0]).abs() < 0.015 && (first[1] - second[1]).abs() < 0.015
}

/// Jitter is the independent upscaling jitter in pixels before NGX sign inversion.
pub(crate) fn take(resource_view: View, jitter: [f32; 2]) -> Result<Matched, &'static str> {
    take_from(timeline()?, resource_view, jitter, &STAMP_MISMATCHES)
}

pub(super) fn take_from(
    timeline: &Timeline,
    resource_view: View,
    jitter: [f32; 2],
    mismatches: &AtomicU64,
) -> Result<Matched, &'static str> {
    let mut routes = timeline
        .routes
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    prune(&mut routes, resource_view.frame);
    let Some(route) = routes.iter().rev().find(|this_route| {
        this_route.view == resource_view
            && jitter_matches(
                this_route.camera.jitter_pixels(resource_view.render),
                jitter,
            )
    }) else {
        mismatches.fetch_add(1, Ordering::Relaxed);
        return Err("no raw reflection trace matches this frame, depth, extent and jitter");
    };
    if route.stale {
        mismatches.fetch_add(1, Ordering::Relaxed);
        return Err("raw reflection trace stamp is stale");
    }
    Ok(Matched {
        distance: route.distance.clone(),
        owners: route.owners.clone(),
        grid: route.grid,
        camera: route.camera,
        view: resource_view,
        stamp: route.stamp.clone(),
        clock: timeline.clock.clone(),
    })
}

pub(crate) fn stamp_mismatches() -> u64 {
    STAMP_MISMATCHES.load(Ordering::Relaxed)
}

pub(crate) fn clear() {
    if let Some(Ok(timeline)) = TIMELINE.get() {
        timeline
            .routes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clear();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::rrraw::energy::tests::Fixture;

    pub(in crate::rrraw) fn camera_fixture() -> [u8; 480] {
        let mut data_words = [0u32; 120];
        for displacement in [0, 16, 32] {
            for index in 0..4 {
                data_words[displacement + index * 5] = 1.0f32.to_bits();
            }
        }
        data_words[24] = (-0.25f32 / 640.0).to_bits();
        data_words[25] = (-0.125f32 / 360.0).to_bits();
        data_words[26] = 0;
        data_words[27] = (-1.0f32).to_bits();
        data_words[30] = 1.0f32.to_bits();
        data_words[31] = 0;
        data_words
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>()
            .try_into()
            .unwrap()
    }

    pub(in crate::rrraw) fn timeline_fixture(device: &ID3D12Device) -> Timeline {
        Timeline {
            clock: buffer(device).unwrap(),
            routes: Mutex::default(),
        }
    }

    #[test]
    fn rrraw_finish_reports_serial_when_the_list_drops_after_signal_hooks() {
        let host = crate::host::host().unwrap();
        let ring = mismatch_ring().unwrap();
        let earlier = gpu_stamp_mismatches();
        let list = host.new_list().unwrap();
        list.after_signal(ring.acquire().unwrap().finish(&list.list, 167));
        assert_eq!(poll_stamp(), Ok(None));
        list.close();
        list.release();
        assert_eq!(poll_stamp(), Ok(Some((167, Stamp::Mismatched))));
        assert_eq!(gpu_stamp_mismatches(), earlier + 1);
        assert_eq!(poll_stamp(), Ok(None));
    }

    #[test]
    fn rrraw_every_completed_readback_is_reported_once_with_its_serial_and_verdict() {
        let test_setup = Fixture::new();
        let ring = MismatchRing::new(&test_setup.device).unwrap();
        for (serial, value) in [(71, 7), (72, 7), (73, 8)] {
            ring.acquire()
                .unwrap()
                .submitted(serial, QueueFence { queue: 0, value });
        }
        let second_differs = |index: usize| Ok(index == 1);
        assert_eq!(
            ring.poll_with(|_| 6, second_differs),
            Ok(None),
            "the control: nothing is reported before its fence"
        );
        assert_eq!(
            ring.poll_with(|_| 7, second_differs),
            Ok(Some((71, Stamp::Matched)))
        );
        assert_eq!(
            ring.count.load(Ordering::Relaxed),
            0,
            "a match is not counted as a mismatch"
        );
        assert_eq!(
            ring.poll_with(|_| 7, second_differs),
            Ok(Some((72, Stamp::Mismatched)))
        );
        assert_eq!(ring.count.load(Ordering::Relaxed), 1);
        assert_eq!(
            ring.poll_with(|_| 7, second_differs),
            Ok(None),
            "the third waits for its own fence"
        );
        assert_eq!(
            ring.poll_with(|_| 8, second_differs),
            Ok(Some((73, Stamp::Matched)))
        );
        assert_eq!(ring.poll_with(|_| 8, second_differs), Ok(None));
    }

    #[test]
    fn rrraw_readback_errors_keep_the_serial() {
        let test_setup = Fixture::new();
        let ring = MismatchRing::new(&test_setup.device).unwrap();
        for serial in [71, 72] {
            ring.acquire()
                .unwrap()
                .submitted(serial, QueueFence { queue: 0, value: 7 });
        }
        assert_eq!(
            ring.poll_with(|_| 7, |_| Err("fixture map failed")),
            Err((71, "fixture map failed"))
        );
        assert_eq!(
            ring.poll_with(|_| u64::MAX, |_| panic!("mapped a removed device")),
            Err((72, "raw reflection stamp readback device was removed"))
        );
        assert_eq!(ring.poll(|_| u64::MAX), Ok(None));
    }

    #[test]
    fn rrraw_present_prunes_routes_past_eight_frames() {
        use crate::rrraw::energy::tests::{READ, bytes_u32};
        let host = crate::host::host().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let list = host.new_list().unwrap();
        let render = [1, 1];
        let distance = on_device_result.texture(
            render,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            &bytes_u32([0]),
            READ,
            false,
        );
        let owners = on_device_result.texture(
            render,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0]),
            READ,
            false,
        );
        let resource_view = View {
            frame: 51,
            depth_serial: 39,
            render,
        };
        note(
            &list,
            resource_view,
            render,
            &distance,
            &owners,
            &camera_fixture(),
            false,
        )
        .unwrap();
        let total = || timeline().unwrap().routes.lock().unwrap().len();
        assert_eq!(total(), 1);
        present(&list, 59).unwrap();
        assert_eq!(total(), 1);
        present(&list, 60).unwrap();
        assert_eq!(total(), 0);
        list.close();
    }

    #[test]
    fn rrraw_drawn_routes_use_viewport_and_choose_the_latest_compatible_note() {
        use crate::rrraw::energy::tests::{READ, bytes_u32};
        let mut test_setup = Fixture::new();
        let resource_view = View::from_drawn_viewport(71, 3, [1279.6, 720.0]).unwrap();
        assert_eq!(resource_view.render, [1280, 720]);
        assert!(View::from_drawn_viewport(71, 3, [f32::INFINITY, 720.0]).is_err());
        let small = View::from_drawn_viewport(71, 3, [5.0, 3.0]).unwrap();
        let grid = [3, 2];
        let allocation = [8, 4];
        let distance = test_setup.texture(
            allocation,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let other_distance = test_setup.texture(
            allocation,
            DXGI_FORMAT_R16G16_FLOAT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let owners = test_setup.texture(
            allocation,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let other_owners = test_setup.texture(
            allocation,
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([0; 32]),
            READ,
            false,
        );
        let raw_bytes = camera_fixture();
        let camera = Camera::of_bytes(&raw_bytes).unwrap();
        assert_eq!(camera.view_to_world[0], [1.0, 0.0, 0.0, 0.0]);
        assert_eq!(camera.projection[3][2], 1.0);
        assert_eq!(camera.jitter_pixels(resource_view.render), [0.25, -0.125]);
        let timeline = Timeline {
            clock: buffer(&test_setup.device).unwrap(),
            routes: Mutex::new(VecDeque::new()),
        };
        let list = list2(&test_setup.list).unwrap();
        let mismatches = AtomicU64::new(0);
        let jitter = camera.jitter_pixels(small.render);
        let note_on_result = note_on(
            &list, &timeline, small, grid, &distance, &owners, &raw_bytes, false,
        )
        .unwrap();
        let result = note_on(
            &list, &timeline, small, grid, &distance, &owners, &raw_bytes, false,
        )
        .unwrap();
        assert!(note_on_result == result);
        assert_eq!(timeline.routes.lock().unwrap().len(), 1);
        let first = take_from(&timeline, small, jitter, &mismatches).unwrap();
        assert!(first.distance == distance && first.owners == owners);
        assert_eq!(first.view.render, [5, 3]);
        assert_eq!(first.grid, grid);
        let outcome = note_on(
            &list,
            &timeline,
            small,
            grid,
            &other_distance,
            &other_owners,
            &raw_bytes,
            false,
        )
        .unwrap();
        assert!(note_on_result != outcome);
        let second = take_from(&timeline, small, jitter, &mismatches).unwrap();
        assert!(second.distance == other_distance && second.owners == other_owners);
        let future = View { frame: 72, ..small };
        let future_stamp = note_on(
            &list,
            &timeline,
            future,
            grid,
            &other_distance,
            &other_owners,
            &raw_bytes,
            false,
        )
        .unwrap();
        assert!(future_stamp == outcome);
        assert!(take_from(&timeline, small, jitter, &mismatches).is_ok());
        assert!(
            take_from(&timeline, small, jitter, &mismatches)
                .unwrap()
                .stamp
                == future_stamp
        );
        assert_eq!(mismatches.load(Ordering::Relaxed), 0);
        prune(&mut timeline.routes.lock().unwrap(), 80);
        assert_eq!(timeline.routes.lock().unwrap().len(), 1);
        prune(&mut timeline.routes.lock().unwrap(), 81);
        assert!(timeline.routes.lock().unwrap().is_empty());
    }

    #[test]
    fn rrraw_hit_route_matches_depth_size_frame_and_jitter_and_counts_stale_stamp() {
        let test_setup = Fixture::new();
        let clock = buffer(&test_setup.device).unwrap();
        let resource_view = View {
            frame: u64::from(u32::MAX) + 2,
            depth_serial: 32,
            render: [1280, 720],
        };
        let jitter = [0.25, -0.125];
        let raw_bytes = camera_fixture();
        let camera = Camera::of_bytes(&raw_bytes).unwrap();
        assert_eq!(camera.jitter_pixels(resource_view.render), jitter);
        let timeline = Timeline {
            clock,
            routes: Mutex::new(VecDeque::from([Route {
                view: resource_view,
                grid: resource_view.render,
                distance: buffer(&test_setup.device).unwrap(),
                owners: buffer(&test_setup.device).unwrap(),
                camera,
                stamp: buffer(&test_setup.device).unwrap(),
                stale: false,
            }])),
        };
        let mismatches = AtomicU64::new(0);
        assert!(take_from(&timeline, resource_view, jitter, &mismatches).is_ok());
        assert!(
            take_from(
                &timeline,
                resource_view,
                [jitter[0] + 0.014, jitter[1]],
                &mismatches
            )
            .is_ok()
        );
        assert_eq!(mismatches.load(Ordering::Relaxed), 0);
        let old_epoch = View {
            frame: 1,
            ..resource_view
        };
        let other_depth = View {
            depth_serial: 33,
            ..resource_view
        };
        let other_size = View {
            render: [1281, 720],
            ..resource_view
        };
        for wrong in [old_epoch, other_depth, other_size] {
            assert!(take_from(&timeline, wrong, jitter, &mismatches).is_err());
        }
        assert!(
            take_from(
                &timeline,
                resource_view,
                [jitter[0] + 0.016, jitter[1]],
                &mismatches
            )
            .is_err()
        );
        timeline.routes.lock().unwrap()[0].stale = true;
        assert_eq!(
            take_from(&timeline, resource_view, jitter, &mismatches).err(),
            Some("raw reflection trace stamp is stale")
        );
        assert_eq!(mismatches.load(Ordering::Relaxed), 5);
    }
}
