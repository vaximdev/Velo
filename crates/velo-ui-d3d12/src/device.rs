use std::any::Any;
use std::ffi::CStr;
use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, E_INVALIDARG, ERROR_TIMEOUT, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Error, IUnknown, Interface, Result, s};

use crate::retain::Retention;
pub use crate::ring::DeviceOwnership;
use crate::ring::{Exhausted, WAIT_BUDGET, WaitError, signal_after_execute, wait_bounded};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterKind {
    Hardware,
    Warp,
}

pub struct Gpu {
    pub device: ID3D12Device,
    pub queue: ID3D12CommandQueue,
    pub fence: ID3D12Fence,
    next_fence: u64,
    pub adapter: String,
    pub info: Option<ID3D12InfoQueue>,
    pub debug_route: Option<&'static str>,
    event: HANDLE,
    ownership: DeviceOwnership,
    wait_budget: Duration,
    retired: Retention<Box<dyn Any>>,
}

pub const FALLBACK_ADAPTER_NAME: &str = "D3D12 Adapter";

pub struct EngineDevice {
    pub device: ID3D12Device,
    pub queue: ID3D12CommandQueue,
    pub debug_route: Option<&'static str>,
}

pub const AGILITY_SDK_VERSION: u32 = 620;

enum DebugRoute {
    AgilityFactory(ID3D12DeviceFactory),
    System,
}

impl DebugRoute {
    fn name(&self) -> &'static str {
        match self {
            DebugRoute::AgilityFactory(_) => "agility-device-factory",
            DebugRoute::System => "system",
        }
    }
}

unsafe fn agility_debug_factory() -> Result<ID3D12DeviceFactory> {
    unsafe {
        let mut config: Option<ID3D12SDKConfiguration1> = None;
        D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config)?;
        let config = config.ok_or_else(windows::core::Error::empty)?;
        let factory: ID3D12DeviceFactory =
            config.CreateDeviceFactory(AGILITY_SDK_VERSION, s!(".\\D3D12\\"))?;
        let debug: ID3D12Debug = factory.GetConfigurationInterface(&CLSID_D3D12Debug)?;
        debug.EnableDebugLayer();
        Ok(factory)
    }
}

unsafe fn enable_debug_layer() -> Result<DebugRoute> {
    unsafe {
        match agility_debug_factory() {
            Ok(f) => Ok(DebugRoute::AgilityFactory(f)),
            Err(agility) => {
                let mut dbg: Option<ID3D12Debug> = None;
                D3D12GetDebugInterface(&mut dbg).map_err(|system| {
                    windows::core::Error::new(
                        system.code(),
                        format!(
                            "debug layer unavailable: agility factory {agility}; system {system}"
                        ),
                    )
                })?;
                dbg.ok_or_else(windows::core::Error::empty)?
                    .EnableDebugLayer();
                Ok(DebugRoute::System)
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct DebugReport {
    pub errors: u32,
    pub warnings: u32,
    pub messages: Vec<String>,
}

fn adapter_text(descriptor: &DXGI_ADAPTER_DESC1) -> String {
    let length = descriptor
        .Description
        .iter()
        .position(|&item| item == 0)
        .unwrap_or(descriptor.Description.len());
    String::from_utf16_lossy(&descriptor.Description[..length])
}

fn adapter_name(device: &ID3D12Device) -> Result<String> {
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid())?;
        Ok(adapter_text(&adapter.GetDesc1()?))
    }
}

fn name_or_fallback(name: Result<String>) -> String {
    name.ok()
        .filter(|this_name| !this_name.is_empty())
        .unwrap_or_else(|| FALLBACK_ADAPTER_NAME.to_owned())
}

fn same_object(first: &impl Interface, second: &impl Interface) -> Result<bool> {
    Ok(first.cast::<IUnknown>()?.as_raw() == second.cast::<IUnknown>()?.as_raw())
}

pub fn is_timeout(error: &Error) -> bool {
    error.code() == ERROR_TIMEOUT.to_hresult()
}

pub fn configure_info_queue(details_queue: &ID3D12InfoQueue) -> Result<()> {
    unsafe {
        details_queue.SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_ERROR, false)?;
        details_queue.SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_CORRUPTION, false)?;
        details_queue.SetMessageCountLimit(4096)
    }
}

pub fn create_device(category: AdapterKind, debug_layer: bool) -> Result<EngineDevice> {
    unsafe {
        let debug = if debug_layer {
            Some(enable_debug_layer()?)
        } else {
            None
        };
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter1 = match category {
            AdapterKind::Hardware => {
                factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?
            }
            AdapterKind::Warp => factory.EnumWarpAdapter()?,
        };
        let mut device: Option<ID3D12Device> = None;
        match &debug {
            Some(DebugRoute::AgilityFactory(agility_factory)) => {
                agility_factory.CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?
            }
            _ => D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?,
        }
        let device = device.ok_or_else(Error::empty)?;
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })?;
        Ok(EngineDevice {
            device,
            queue,
            debug_route: debug.map(|this_debug| this_debug.name()),
        })
    }
}

impl Gpu {
    pub fn new(category: AdapterKind, debug_layer: bool) -> Result<Self> {
        let engine = create_device(category, debug_layer)?;
        let mut gpu = Self::from_queue(&engine.device, &engine.queue, DeviceOwnership::Owned)?;
        gpu.debug_route = engine.debug_route;
        if debug_layer {
            let ok_or_else_result = gpu.info.as_ref().ok_or_else(|| {
                Error::new(E_FAIL, "debug layer on but the device has no info queue")
            })?;
            configure_info_queue(ok_or_else_result)?;
        }
        Ok(gpu)
    }

    pub fn from_queue(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        ownership: DeviceOwnership,
    ) -> Result<Self> {
        unsafe {
            if queue.GetDesc().Type != D3D12_COMMAND_LIST_TYPE_DIRECT {
                return Err(Error::new(E_INVALIDARG, "the overlay needs a direct queue"));
            }
            let mut holder: Option<ID3D12Device> = None;
            queue.GetDevice(&mut holder)?;
            let holder = holder.ok_or_else(Error::empty)?;
            if !same_object(&holder, device)? {
                return Err(Error::new(
                    E_INVALIDARG,
                    "the queue belongs to a different device",
                ));
            }
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Self {
                device: device.clone(),
                queue: queue.clone(),
                fence,
                next_fence: 1,
                adapter: name_or_fallback(adapter_name(device)),
                info: device.cast().ok(),
                debug_route: None,
                event,
                ownership,
                wait_budget: WAIT_BUDGET,
                retired: Retention::new(),
            })
        }
    }

    pub fn ownership(&self) -> DeviceOwnership {
        self.ownership
    }

    pub fn set_wait_budget(&mut self, allowance: Duration) {
        self.wait_budget = allowance;
    }

    pub fn execute(&mut self, list: &ID3D12GraphicsCommandList) -> Result<u64> {
        self.execute_signalled(list, |queue, fence, value| unsafe {
            queue.Signal(fence, value).is_ok()
        })
    }

    pub(crate) fn execute_signalled(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        mut signal: impl FnMut(&ID3D12CommandQueue, &ID3D12Fence, u64) -> bool,
    ) -> Result<u64> {
        self.reclaim();
        let queue = self.queue.clone();
        let fence = self.fence.clone();
        let value = self.next_fence;
        unsafe {
            queue.ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
        }
        self.signal_executed(|| signal(&queue, &fence, value))
    }

    /// Signals the next fence value on the shared queue after a command list
    /// the engine executed itself, returning the value to pass to `submitted`.
    pub fn signal_submitted(&mut self) -> Result<u64> {
        let queue = self.queue.clone();
        let fence = self.fence.clone();
        let value = self.next_fence;
        self.signal_executed(|| unsafe { queue.Signal(&fence, value).is_ok() })
    }

    fn signal_executed(&mut self, signal: impl FnMut() -> bool) -> Result<u64> {
        let value = self.next_fence;
        signal_after_execute(
            signal,
            || unsafe { self.device.GetDeviceRemovedReason() },
            || self.signals_exhausted(),
        )?;
        self.next_fence += 1;
        Ok(value)
    }

    fn signals_exhausted(&self) -> Error {
        if self.ownership.on_signal_exhausted() == Exhausted::RemoveDevice
            && let Ok(device) = self.device.cast::<ID3D12Device5>()
        {
            unsafe { device.RemoveDevice() };
        }
        DXGI_ERROR_DEVICE_REMOVED.into()
    }

    fn removed(&self) -> Error {
        match unsafe { self.device.GetDeviceRemovedReason() } {
            Err(error) => error,
            Ok(()) => Error::new(E_FAIL, "fence reported device removal"),
        }
    }

    pub fn completed(&self) -> Result<u64> {
        let v = unsafe { self.fence.GetCompletedValue() };
        if v == u64::MAX {
            return Err(self.removed());
        }
        Ok(v)
    }

    pub fn wait(&self, value: u64) -> Result<()> {
        let mut armed = false;
        let waited = wait_bounded(
            value,
            self.wait_budget,
            || self.completed(),
            |slice| unsafe {
                if !armed {
                    self.fence.SetEventOnCompletion(value, self.event)?;
                    armed = true;
                }
                let millis = u32::try_from(slice.as_millis()).unwrap_or(u32::MAX);
                let w = WaitForSingleObject(self.event, millis);
                if w != WAIT_OBJECT_0 && w != WAIT_TIMEOUT {
                    return Err(Error::new(
                        E_FAIL,
                        format!("fence wait returned {:#x}", w.0),
                    ));
                }
                self.device.GetDeviceRemovedReason()
            },
        );
        match waited {
            Ok(()) => unsafe { self.device.GetDeviceRemovedReason() },
            Err(WaitError::Lost(lost)) => Err(lost),
            Err(WaitError::TimedOut {
                reached,
                wanted: desired,
            }) => Err(Error::new(
                ERROR_TIMEOUT.to_hresult(),
                format!("fence stuck at {reached} waiting for {desired}"),
            )),
        }
    }

    pub fn idle(&mut self) -> Result<()> {
        let value = self.next_fence;
        unsafe { self.queue.Signal(&self.fence, value)? };
        self.next_fence += 1;
        self.wait(value)?;
        self.retired.idle_proven(value);
        Ok(())
    }

    pub fn retire_after(&mut self, fence: u64, keep: impl Any) {
        self.retired.after(fence, Box::new(keep));
    }

    pub fn retire_unfenced(&mut self, keep: impl Any) {
        self.retired.unfenced(Box::new(keep));
    }

    pub fn retired(&self) -> usize {
        self.retired.len()
    }

    pub fn retired_unfenced(&self) -> usize {
        self.retired.unfenced_len()
    }

    pub(crate) fn retention(&self) -> Retention<Box<dyn Any>> {
        self.retired.clone()
    }

    pub fn reclaim(&mut self) {
        if let Ok(finished) = self.completed() {
            self.retired.reclaim(finished);
        }
    }

    pub fn timestamp_frequency(&self) -> Result<u64> {
        unsafe { self.queue.GetTimestampFrequency() }
    }

    pub fn debug_report(&self) -> DebugReport {
        let mut this_debug_report = DebugReport::default();
        let Some(details) = &self.info else {
            return this_debug_report;
        };
        unsafe {
            for index in 0..details.GetNumStoredMessages() {
                let mut length = 0usize;
                if details.GetMessage(index, None, &mut length).is_err() || length == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; length.div_ceil(8)];
                let notice = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if details
                    .GetMessage(index, Some(notice), &mut length)
                    .is_err()
                {
                    continue;
                }
                let this_message = &*notice;
                let contents = if this_message.pDescription.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(this_message.pDescription.cast())
                        .to_string_lossy()
                        .into_owned()
                };
                let sev = this_message.Severity;
                if sev == D3D12_MESSAGE_SEVERITY_ERROR || sev == D3D12_MESSAGE_SEVERITY_CORRUPTION {
                    this_debug_report.errors += 1;
                } else if sev == D3D12_MESSAGE_SEVERITY_WARNING {
                    this_debug_report.warnings += 1;
                } else {
                    continue;
                }
                this_debug_report
                    .messages
                    .push(format!("{:?} {}: {}", sev, this_message.ID.0, contents));
            }
        }
        this_debug_report
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        let _ = self.idle();
        // Always release the Win32 event handle on teardown; the kernel keeps
        // the underlying KEVENT alive if a pending fence wait still references it.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::rc::Rc;
    use std::sync::{Mutex, MutexGuard};
    use std::time::Instant;
    use windows::Win32;

    use super::*;

    static DEVICES: Mutex<()> = Mutex::new(());

    pub(crate) fn one_device_test_at_a_time() -> MutexGuard<'static, ()> {
        DEVICES.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn test_engine() -> EngineDevice {
        // Some compatibility runtimes expose only their default software adapter.
        match create_device(AdapterKind::Warp, false) {
            Err(error) if error.code() == Win32::Foundation::E_NOTIMPL => {
                create_device(AdapterKind::Hardware, false).unwrap()
            }
            engine => engine.unwrap(),
        }
    }

    fn closed_list(device: &ID3D12Device) -> (ID3D12CommandAllocator, ID3D12GraphicsCommandList) {
        unsafe {
            let command_allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &command_allocator, None)
                .unwrap();
            list.Close().unwrap();
            (command_allocator, list)
        }
    }

    fn stall(engine: &EngineDevice) -> ID3D12Fence {
        unsafe {
            let blocker: ID3D12Fence = engine.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            engine.queue.Wait(&blocker, 1).unwrap();
            blocker
        }
    }

    pub(crate) struct Stall(ID3D12Fence);

    impl Stall {
        pub(crate) fn new(engine: &EngineDevice) -> Self {
            Self(stall(engine))
        }

        pub(crate) fn clear(&self) {
            unsafe { self.0.Signal(1) }.unwrap();
        }
    }

    impl Drop for Stall {
        fn drop(&mut self) {
            let _ = unsafe { self.0.Signal(1) };
        }
    }

    pub(crate) fn refs(object: &impl Interface) -> u32 {
        let unknown: IUnknown = object.cast().unwrap();
        unsafe {
            let raw_value = unknown.as_raw();
            (Interface::vtable(&unknown).AddRef)(raw_value);
            (Interface::vtable(&unknown).Release)(raw_value)
        }
    }

    #[test]
    fn a_failed_adapter_lookup_falls_back_to_a_default_name() {
        assert_eq!(
            name_or_fallback(Err(Error::new(E_FAIL, "no adapter"))),
            FALLBACK_ADAPTER_NAME
        );
        assert_eq!(name_or_fallback(Ok(String::new())), FALLBACK_ADAPTER_NAME);
        assert_eq!(name_or_fallback(Ok("GB202".into())), "GB202");
    }

    #[test]
    fn from_queue_drives_the_engine_queue_on_one_fence_timeline() {
        let _one = one_device_test_at_a_time();
        let engine = create_device(AdapterKind::Hardware, false).unwrap();
        let mut gpu =
            Gpu::from_queue(&engine.device, &engine.queue, DeviceOwnership::SharedEngine).unwrap();
        eprintln!("from_queue SharedEngine adapter: {}", gpu.adapter);
        assert_eq!(gpu.ownership(), DeviceOwnership::SharedEngine);
        assert!(same_object(&gpu.queue, &engine.queue).unwrap());
        assert!(same_object(&gpu.device, &engine.device).unwrap());
        assert!(!gpu.adapter.is_empty());
        let (_a, list) = closed_list(&engine.device);
        let first = gpu.execute(&list).unwrap();
        gpu.wait(first).unwrap();
        let second = gpu.execute(&list).unwrap();
        gpu.wait(second).unwrap();
        gpu.idle().unwrap();
        assert_eq!((first, second, gpu.completed().unwrap()), (1, 2, 3));
    }

    #[test]
    fn from_queue_rejects_a_foreign_or_non_direct_queue() {
        let _one = one_device_test_at_a_time();
        let engine = create_device(AdapterKind::Warp, false).unwrap();
        let another = create_device(AdapterKind::Hardware, false).unwrap();
        assert!(!same_object(&engine.device, &another.device).unwrap());
        let foreign = Gpu::from_queue(
            &engine.device,
            &another.queue,
            DeviceOwnership::SharedEngine,
        );
        assert_eq!(foreign.err().map(|item| item.code()), Some(E_INVALIDARG));
        let duplicate: ID3D12CommandQueue = unsafe {
            engine
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COPY,
                    ..Default::default()
                })
                .unwrap()
        };
        let not_direct = Gpu::from_queue(&engine.device, &duplicate, DeviceOwnership::SharedEngine);
        assert_eq!(not_direct.err().map(|item| item.code()), Some(E_INVALIDARG));
    }

    #[test]
    fn a_shared_engine_device_survives_running_out_of_signals() {
        let _one = one_device_test_at_a_time();
        let engine = test_engine();
        let mut gpu =
            Gpu::from_queue(&engine.device, &engine.queue, DeviceOwnership::SharedEngine).unwrap();
        let mut tries = 0;
        let error = gpu
            .signal_executed(|| {
                tries += 1;
                false
            })
            .unwrap_err();
        assert_eq!(tries, 9);
        assert_eq!(error.code(), DXGI_ERROR_DEVICE_REMOVED);
        unsafe { engine.device.GetDeviceRemovedReason() }.unwrap();
        gpu.idle().unwrap();
    }

    #[test]
    fn an_owned_device_is_removed_when_signals_run_out() {
        let _one = one_device_test_at_a_time();
        let engine = create_device(AdapterKind::Warp, false).unwrap();
        let mut gpu =
            Gpu::from_queue(&engine.device, &engine.queue, DeviceOwnership::Owned).unwrap();
        let error = gpu.signal_executed(|| false).unwrap_err();
        assert_eq!(error.code(), DXGI_ERROR_DEVICE_REMOVED);
        assert!(unsafe { engine.device.GetDeviceRemovedReason() }.is_err());
    }

    #[test]
    fn a_stalled_queue_times_out_and_keeps_retired_objects_until_it_drains() {
        let _one = one_device_test_at_a_time();
        let engine = test_engine();
        let mut gpu =
            Gpu::from_queue(&engine.device, &engine.queue, DeviceOwnership::SharedEngine).unwrap();
        gpu.set_wait_budget(Duration::from_millis(50));
        let blocker = stall(&engine);
        let (_a, list) = closed_list(&engine.device);
        let fence = gpu.execute(&list).unwrap();
        let started = Instant::now();
        let error = gpu.wait(fence).unwrap_err();
        assert!(is_timeout(&error), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
        let keep = Rc::new(());
        gpu.retire_after(fence, Rc::clone(&keep));
        gpu.reclaim();
        assert!(gpu.idle().is_err_and(|e| is_timeout(&e)));
        assert_eq!((Rc::strong_count(&keep), gpu.retired()), (2, 1));
        unsafe { blocker.Signal(1) }.unwrap();
        gpu.set_wait_budget(WAIT_BUDGET);
        gpu.idle().unwrap();
        assert_eq!((Rc::strong_count(&keep), gpu.retired()), (1, 0));
    }
}
