use crate::ring;
use std::ffi::CStr;
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Interface, Result, s};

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

impl Gpu {
    pub fn new(category: AdapterKind, debug_layer: bool) -> Result<Self> {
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
            let descriptor = adapter.GetDesc1()?;
            let length = descriptor
                .Description
                .iter()
                .position(|&item| item == 0)
                .unwrap_or(descriptor.Description.len());
            let name = String::from_utf16_lossy(&descriptor.Description[..length]);
            let mut device: Option<ID3D12Device> = None;
            match &debug {
                Some(DebugRoute::AgilityFactory(agility_factory)) => {
                    agility_factory.CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?
                }
                _ => D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?,
            }
            let device = device.ok_or_else(windows::core::Error::empty)?;
            let details = if debug_layer {
                Some(device.cast::<ID3D12InfoQueue>()?)
            } else {
                None
            };
            if let Some(this_details) = &details {
                this_details.SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_ERROR, false)?;
                this_details.SetBreakOnSeverity(D3D12_MESSAGE_SEVERITY_CORRUPTION, false)?;
                this_details.SetMessageCountLimit(4096)?;
            }
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            let debug_route = debug.map(|this_debug| this_debug.name());
            Ok(Self {
                device,
                queue,
                fence,
                next_fence: 1,
                adapter: name,
                info: details,
                debug_route,
                event,
            })
        }
    }

    /// Borrow the host direct queue with a dedicated monotonic fence.
    pub fn from_queue(queue: ID3D12CommandQueue) -> Result<Self> {
        unsafe {
            if queue.GetDesc().Type != D3D12_COMMAND_LIST_TYPE_DIRECT {
                return Err(E_FAIL.into());
            }
            let mut device: Option<ID3D12Device> = None;
            queue.GetDevice(&mut device)?;
            let device = device.ok_or_else(windows::core::Error::empty)?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Self {
                device,
                queue,
                fence,
                next_fence: 1,
                adapter: "Host".into(),
                info: None,
                debug_route: None,
                event: CreateEventW(None, false, false, None)?,
            })
        }
    }
    pub fn execute(&mut self, list: &ID3D12GraphicsCommandList) -> Result<u64> {
        let value = self.next_fence;
        unsafe {
            self.queue
                .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
            // Execution is irrevocable. Keep the caller's staging and slots alive
            // until we can return a real fence or the device has been removed.
            ring::signal_after_execute(
                || self.queue.Signal(&self.fence, value).is_ok(),
                || self.device.GetDeviceRemovedReason(),
                || {
                    // Retire any queued work before staging resources unwind.
                    if let Ok(device) = self.device.cast::<ID3D12Device5>() {
                        device.RemoveDevice();
                    }
                    DXGI_ERROR_DEVICE_REMOVED.into()
                },
            )?;
        }
        self.next_fence += 1;
        Ok(value)
    }

    fn removed(&self) -> windows::core::Error {
        match unsafe { self.device.GetDeviceRemovedReason() } {
            Err(error) => error,
            Ok(()) => windows::core::Error::new(E_FAIL, "fence reported device removal"),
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
        if self.completed()? < value {
            unsafe {
                if self.fence.SetEventOnCompletion(value, self.event).is_err() {
                    while self.completed()? < value {
                        thread::sleep(Duration::from_millis(2));
                    }
                    return self.device.GetDeviceRemovedReason();
                }
                let w = WaitForSingleObject(self.event, INFINITE);
                if w != WAIT_OBJECT_0 {
                    while self.completed()? < value {
                        thread::sleep(Duration::from_millis(2));
                    }
                }
            }
            if self.completed()? < value {
                return Err(windows::core::Error::new(
                    E_FAIL,
                    "fence event fired before the fence reached its value",
                ));
            }
        }
        unsafe { self.device.GetDeviceRemovedReason() }
    }

    pub fn idle(&mut self) -> Result<()> {
        let value = self.next_fence;
        unsafe { self.queue.Signal(&self.fence, value)? };
        self.next_fence += 1;
        self.wait(value)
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
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}
