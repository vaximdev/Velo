//! HWND and swap chain ownership ends before crossing the Play boundary.
use crate::GameStart;
use crate::gui::{Action, AppState, CloseGate, Input};
use anyhow::{Context, Result, ensure};
use std::env;
use std::process::Child;
use std::process::Command;
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use velo_launcher::{self as core, discover, updater::relaunch_launcher};
use velo_ui::{
    primitives::{OutputSpec, SLOT_MIDDLE},
    raster::Image,
    resolve::OutputMode,
};
use velo_ui_d3d12::{
    device::{AdapterKind, Gpu},
    renderer::{Background, ExternalTarget, OneShot, UiRenderer},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D12::*,
            Dwm::*,
            Dxgi::{Common::*, *},
            Gdi::*,
        },
        System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::WaitForSingleObject},
        UI::{
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::{Common::COMDLG_FILTERSPEC, *},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, w},
};
use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
const WM_MOUSELEAVE: u32 = 0x02a3;
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const RTV: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
const FLAGS: DXGI_SWAP_CHAIN_FLAG = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;

use velo_ui_d3d12::probe::{Offscreen, OffscreenFormat};
enum Destination {
    Window(IDXGISwapChain3),
    Headless(Offscreen, String),
}
struct Chain {
    gpu: Gpu,
    ui: UiRenderer,
    swap: Destination,
    latency: HANDLE,
    heap: ID3D12DescriptorHeap,
    cmd: OneShot,
    background: [Option<Background>; 2],
    bg_rev: u64,
    atlas: u64,
    occluded: bool,
    kind: AdapterKind,
}
impl Drop for Chain {
    fn drop(&mut self) {
        let _ = self.gpu.idle();
        if !self.latency.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.latency);
            }
        }
    }
}
impl Chain {
    fn new(
        window: HWND,
        specification: OutputSpec,
        category: AdapterKind,
        smoke: bool,
    ) -> Result<Self> {
        unsafe {
            let mut gpu = Gpu::new(category, false)?;
            let initial = if smoke {
                OutputSpec::new(640, 400, specification.epoch.wrapping_sub(1))
            } else {
                specification
            };
            let mut ui_renderer =
                UiRenderer::new(&mut gpu, initial, Default::default(), OutputMode::SdrUnorm)?;
            if smoke {
                ensure!(
                    ui_renderer.resize(&mut gpu, 0, 1).is_err() && ui_renderer.spec() == initial
                );
                ensure!(
                    ui_renderer.resize(&mut gpu, specification.width, specification.height)?
                        == specification
                );
            }
            ui_renderer.gate().publish(SLOT_MIDDLE);
            let heap = gpu.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(
                &D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                },
            )?;
            let command = OneShot::new(&gpu.device)?;
            command.list.Close()?;
            let factory: IDXGIFactory5 = CreateDXGIFactory1()?;
            let descriptor = DXGI_SWAP_CHAIN_DESC1 {
                Width: specification.width,
                Height: specification.height,
                Format: FORMAT,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: FLAGS.0 as u32,
                ..Default::default()
            };
            let (swap, latency) =
                match factory.CreateSwapChainForHwnd(&gpu.queue, window, &descriptor, None, None) {
                    Ok(object) => {
                        let swap: IDXGISwapChain3 = object.cast()?;
                        factory.MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER)?;
                        swap.SetMaximumFrameLatency(1)?;
                        let latency = swap.GetFrameLatencyWaitableObject();
                        ensure!(!latency.is_invalid());
                        (Destination::Window(swap), latency)
                    }
                    Err(error) if smoke => (
                        Destination::Headless(
                            Offscreen::new(
                                &gpu,
                                specification.width,
                                specification.height,
                                OffscreenFormat::Srgb8,
                            )?,
                            format!("{:?}", error.code()),
                        ),
                        HANDLE::default(),
                    ),
                    Err(error) => return Err(error.into()),
                };
            Ok(Self {
                gpu,
                ui: ui_renderer,
                swap,
                latency,
                heap,
                cmd: command,
                background: [None, None],
                bg_rev: 0,
                atlas: 0,
                occluded: false,
                kind: category,
            })
        }
    }
    fn draw(&mut self, app_state: &mut AppState, capture: bool) -> Result<Option<Image>> {
        let specification = app_state.packet.spec();
        unsafe {
            if specification != self.ui.spec() {
                self.gpu.idle()?;
                match &mut self.swap {
                    Destination::Window(swap) => swap.ResizeBuffers(
                        2,
                        specification.width,
                        specification.height,
                        FORMAT,
                        FLAGS,
                    )?,
                    Destination::Headless(t, _) => {
                        *t = Offscreen::new(
                            &self.gpu,
                            specification.width,
                            specification.height,
                            OffscreenFormat::Srgb8,
                        )?
                    }
                }
                ensure!(
                    self.ui
                        .resize(&mut self.gpu, specification.width, specification.height)?
                        == specification
                );
                self.atlas = 0;
            }
            if self.bg_rev != app_state.bg_revision {
                self.background = [None, None];
                self.bg_rev = app_state.bg_revision;
            }
            let background = &mut self.background[app_state.home_bg as usize];
            if background.is_none() {
                *background = Some(Background::upload(&mut self.gpu, &app_state.backdrop)?);
            }
            let atlas = app_state.text.as_ref().unwrap().atlas();
            if self.atlas != atlas.revision() {
                self.ui.upload_atlas(&mut self.gpu, atlas)?;
                self.atlas = atlas.revision();
            }
            let buffer: ID3D12Resource = match &self.swap {
                Destination::Window(swap) => swap.GetBuffer(swap.GetCurrentBackBufferIndex())?,
                Destination::Headless(t, _) => t
                    .target(D3D12_RESOURCE_STATE_PRESENT, false)
                    .resource
                    .clone(),
            };
            let rtv = self.heap.GetCPUDescriptorHandleForHeapStart();
            self.gpu.device.CreateRenderTargetView(
                &buffer,
                Some(&D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: RTV,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                }),
                rtv,
            );
            let target = ExternalTarget {
                resource: &buffer,
                rtv,
                rtv_format: RTV,
                width: specification.width,
                height: specification.height,
                initial_state: D3D12_RESOURCE_STATE_PRESENT,
                final_state: D3D12_RESOURCE_STATE_PRESENT,
                supports_srv: false,
            };
            self.cmd.reset()?;
            let list = &self.cmd.list;
            if capture {
                self.ui.gate().publish(0);
                let invalid = ExternalTarget {
                    width: 1,
                    final_state: D3D12_RESOURCE_STATE_COPY_DEST,
                    ..target
                };
                ensure!(
                    self.ui
                        .record_into_target(&self.gpu, list, &app_state.packet, &invalid, u64::MAX)?
                        .commands
                        == 0
                );
                self.ui.gate().publish(SLOT_MIDDLE);
                ensure!(
                    self.ui
                        .record_into_target(&self.gpu, list, &app_state.packet, &invalid, 0)
                        .is_err()
                );
            }
            background.as_ref().unwrap().restore(list, &target)?;
            let record = self.ui.record_into_target(
                &self.gpu,
                list,
                &app_state.packet,
                &target,
                self.gpu.completed()?,
            )?;
            if record.stamp != Some(app_state.packet.stamp()) || record.draws == 0 {
                if self.ui.frame().has_pending() {
                    self.ui.abandon()?;
                }
                anyhow::bail!("Rejected UI packet")
            }
            if let Err(error) = list.Close() {
                self.ui.abandon()?;
                return Err(error.into());
            }
            // From this point the allocator and upload ring belong to the queue.
            let fence = self.gpu.execute(list)?;
            self.ui.submitted(fence)?;
            self.gpu.wait(fence)?;
            let picture = if capture {
                Some(target.capture_sdr(&mut self.gpu)?)
            } else {
                None
            };
            if let Destination::Window(swap) = &self.swap {
                let status_code = swap.Present(1, DXGI_PRESENT(0));
                status_code.ok()?;
                self.occluded = status_code == DXGI_STATUS_OCCLUDED;
            }
            let (hits, bit_mask) = self
                .ui
                .frame()
                .displayed_hits()
                .context("No displayed packet")?;
            if !self.occluded {
                app_state.publish(hits, bit_mask);
            }
            Ok(picture)
        }
    }
}
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::{Rc, Weak},
};
enum Event {
    Input(Input),
    Clear(bool),
    Activated,
    Settings,
    Dirty,
    Close,
}
thread_local! {
    static VIEW:RefCell<Weak<RefCell<View>>>=const { RefCell::new(Weak::new()) };
    static QUEUE:RefCell<VecDeque<Event>>=const{RefCell::new(VecDeque::new())};
    static HIGH:Cell<Option<u16>>=const{Cell::new(None)};
}
fn send(event: Event) {
    QUEUE.with_borrow_mut(|q| q.push_back(event));
}
fn character(unit: u16) {
    HIGH.with(|waiting| {
        if (0xd800..=0xdbff).contains(&unit) {
            waiting.set(Some(unit));
            return;
        }
        let lead = waiting.take().filter(|_| (0xdc00..=0xdfff).contains(&unit));
        for ch in char::decode_utf16(lead.into_iter().chain([unit])).flatten() {
            if !ch.is_control() {
                send(Event::Input(Input::Char(ch)))
            }
        }
    })
}
unsafe extern "system" fn proc(window: HWND, notice: u32, w: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match notice {
            WM_QUERYENDSESSION | WM_ENDSESSION => {
                if let Some(v) = VIEW.with_borrow(Weak::upgrade)
                    && let Ok(mut v) = v.try_borrow_mut()
                    && v.surface.hwnd == window
                    && let Err(error) = v.app.flush()
                {
                    v.app.log(&format!("Session shutdown: {error:#}"));
                }
                LRESULT(1)
            }
            WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE => {
                let alive = notice == WM_ENTERSIZEMOVE;
                if let Some(v) = VIEW.with_borrow(Weak::upgrade)
                    && let Ok(mut v) = v.try_borrow_mut()
                    && v.surface.hwnd == window
                {
                    v.app.live_resize = alive;
                    if !alive {
                        v.render(true);
                    }
                }
                send(Event::Dirty);
                LRESULT(0)
            }
            WM_SIZE => {
                send(Event::Dirty);
                let current = VIEW.with_borrow(Weak::upgrade);
                if let Some(this_current) = current
                    && let Ok(mut v) = this_current.try_borrow_mut()
                    && v.surface.hwnd == window
                {
                    v.render(true);
                }
                LRESULT(0)
            }
            WM_SETFOCUS => {
                send(Event::Activated);
                DefWindowProcW(window, notice, w, lparam)
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                send(Event::Settings);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = (w.0 >> 16) as i16;
                if delta != 0 {
                    send(Event::Input(Input::Wheel(delta as f32 / 120.)))
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                send(Event::Clear(true));
                LRESULT(0)
            }
            WM_CAPTURECHANGED | WM_KILLFOCUS => {
                HIGH.with(|p| p.set(None));
                send(Event::Clear(false));
                DefWindowProcW(window, notice, w, lparam)
            }
            WM_CHAR => {
                character(w.0 as u16);
                LRESULT(0)
            }
            WM_KEYDOWN if w.0 == 70 && GetKeyState(VK_CONTROL.0 as i32) < 0 => {
                send(Event::Input(Input::Search));
                LRESULT(0)
            }
            WM_DROPFILES => {
                let hdrop = HDROP(w.0 as *mut _);
                let total = DragQueryFileW(hdrop, u32::MAX, None);
                let mut paths = Vec::new();
                for index in 0..total.min(64) {
                    let length = DragQueryFileW(hdrop, index, None);
                    if length > 0 && length < 4096 {
                        let mut buffer = vec![0u16; length as usize + 1];
                        let actual = DragQueryFileW(hdrop, index, Some(&mut buffer));
                        if actual > 0 {
                            paths.push(PathBuf::from(String::from_utf16_lossy(
                                &buffer[..actual as usize],
                            )));
                        }
                    }
                }
                DragFinish(hdrop);
                if !paths.is_empty() {
                    send(Event::Input(Input::DropFiles(paths)));
                }
                LRESULT(0)
            }
            WM_KEYDOWN if matches!(w.0, 8 | 9 | 13 | 27 | 32 | 37..=40) => {
                if !matches!(w.0, 13 | 32) || lparam.0 & (1 << 30) == 0 {
                    send(Event::Input(Input::Key(w.0 as u32)));
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                let x = lparam.0 as i16 as f32;
                let y = (lparam.0 >> 16) as i16 as f32;
                match notice {
                    WM_MOUSEMOVE => {
                        let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: window,
                            ..Default::default()
                        });
                        send(Event::Input(Input::Move(x, y)));
                    }
                    WM_LBUTTONDOWN => {
                        SetCapture(window);
                        send(Event::Input(Input::Down(x, y)));
                    }
                    _ => {
                        send(Event::Input(Input::Up(x, y)));
                        let _ = ReleaseCapture();
                    }
                }
                LRESULT(0)
            }
            WM_PAINT => {
                send(Event::Dirty);
                DefWindowProcW(window, notice, w, lparam)
            }
            WM_GETMINMAXINFO => {
                let details = &mut *(lparam.0 as *mut MINMAXINFO);
                let factor = GetDpiForWindow(window).max(96) as i32;
                let area = work_area(Some(window));
                details.ptMaxTrackSize.x = details.ptMaxTrackSize.x.max(1400 * factor / 96);
                details.ptMaxTrackSize.y = details.ptMaxTrackSize.y.max(920 * factor / 96);
                details.ptMinTrackSize = POINT {
                    x: (1024 * factor / 96).min(area.right - area.left),
                    y: (680 * factor / 96).min(area.bottom - area.top),
                };
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = *(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    window,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_CLOSE => {
                send(Event::Close);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, notice, w, lparam),
        }
    }
}
pub struct Surface {
    hwnd: HWND,
    chain: Option<Chain>,
    tier: u8,
    smoke: bool,
    errors: String,
    rebuilt: bool,
    logged: bool,
}
impl Drop for Surface {
    fn drop(&mut self) {
        self.chain.take();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
impl Surface {
    pub fn new(smoke: bool) -> Result<Self> {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let class = w!("VeloLauncherWindow");
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            let wndclassw = WNDCLASSW {
                hInstance: instance,
                lpszClassName: class,
                lpfnWndProc: Some(proc),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // The icon `build.rs` embeds; a build without it gets the system's default.
                hIcon: LoadIconW(Some(instance), windows::core::PCWSTR(1 as *const u16))
                    .unwrap_or_default(),
                ..Default::default()
            };
            let _ = RegisterClassW(&wndclassw);
            let dpi = GetDpiForSystem() as i32;
            let mut rect = RECT {
                right: 1280 * dpi / 96,
                bottom: 800 * dpi / 96,
                ..Default::default()
            };
            AdjustWindowRectExForDpi(
                &mut rect,
                WS_OVERLAPPEDWINDOW,
                false,
                WINDOW_EX_STYLE(0),
                dpi as u32,
            )?;
            let area = work_area(None);
            let (width, height) = (
                (rect.right - rect.left).min(area.right - area.left),
                (rect.bottom - rect.top).min(area.bottom - area.top),
            );
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("Velo Launcher"),
                WS_OVERLAPPEDWINDOW,
                area.left + (area.right - area.left - width) / 2,
                area.top + (area.bottom - area.top - height) / 2,
                width,
                height,
                None,
                None,
                Some(instance),
                None,
            )?;
            let dark = 1i32;
            let _ = DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const i32).cast(),
                4,
            );
            DragAcceptFiles(window, true);
            let _ = ShowWindow(window, if smoke { SW_SHOWNOACTIVATE } else { SW_SHOW });
            let tier = match env::var("VELO_GUI_RENDERER").as_deref() {
                Ok("warp") => 1,
                Ok("soft") => 2,
                _ => 0,
            };
            Ok(Self {
                hwnd: window,
                chain: None,
                tier,
                smoke,
                errors: String::new(),
                rebuilt: false,
                logged: false,
            })
        }
    }
    pub fn name(&self) -> String {
        self.chain
            .as_ref()
            .map(|this_chain| {
                format!(
                    "{:?} D3D12 / {} / {} {}",
                    this_chain.kind,
                    this_chain.gpu.adapter,
                    match &this_chain.swap {
                        Destination::Window(_) => "flip-discard".into(),
                        Destination::Headless(_, e) => format!("offscreen (HWND swap {e})"),
                    },
                    self.errors
                )
            })
            .unwrap_or_else(|| format!("soft DIB {}", self.errors))
    }
    fn transient(error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<windows::core::Error>()
            .is_some_and(|err| err.code() == DXGI_ERROR_WAIT_TIMEOUT)
            || format!("{error:#}").contains("DXGI wait timeout")
    }
    fn gpu_failure(error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<windows::core::Error>()
            .is_some_and(|err| {
                (err.code().0 as u32 >> 16) == 0x887a && err.code() != DXGI_ERROR_WAIT_TIMEOUT
            })
    }
    fn recover(&mut self, app_state: &mut AppState, error: &anyhow::Error) {
        let lost = error
            .downcast_ref::<windows::core::Error>()
            .is_some_and(|err| {
                matches!(
                    err.code(),
                    DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET
                )
            });
        let rebuild = lost && !self.rebuilt && self.tier < 2;
        let action = if rebuild {
            "rebuilding"
        } else if self.tier < 2 {
            "demoting"
        } else {
            "retrying DIB"
        };
        let notice = format!("tier {} {action}: {error:#}", self.tier);
        app_state.log(&notice);
        self.chain.take();
        self.logged = false;
        if self.tier < 2 {
            self.errors.push_str(&format!("{notice} "));
            self.rebuilt = rebuild;
            if !rebuild {
                self.tier += 1;
            }
        }
        app_state.toast(
            if rebuild {
                "Graphics device reset · Reconnecting"
            } else {
                "Display problem · Retrying with a fallback"
            }
            .into(),
            None,
        );
    }
    pub fn draw(&mut self, app_state: &mut AppState, capture: bool) -> Result<Option<Image>> {
        if self.smoke {
            unsafe {
                let mut notice = MSG::default();
                while PeekMessageW(&mut notice, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&notice);
                }
            }
        }
        while self.tier < 2 {
            let result = (|| -> Result<_> {
                if self.chain.is_none() {
                    self.chain = Some(Chain::new(
                        self.hwnd,
                        app_state.packet.spec(),
                        if self.tier == 0 {
                            AdapterKind::Hardware
                        } else {
                            AdapterKind::Warp
                        },
                        self.smoke,
                    )?);
                }
                let this_chain = self.chain.as_mut().unwrap();
                if !this_chain.latency.is_invalid() && !this_chain.occluded {
                    ensure!(
                        unsafe { WaitForSingleObject(this_chain.latency, 1000) } == WAIT_OBJECT_0,
                        "DXGI wait timeout"
                    )
                }
                this_chain.draw(app_state, capture)
            })();
            match result {
                Ok(picture) => {
                    if !self.logged {
                        app_state.log(&self.name());
                        self.logged = true;
                    }
                    return Ok(picture);
                }
                Err(error) if Self::transient(&error) => return Err(error),
                Err(error) => {
                    self.recover(app_state, &error);
                }
            }
        }
        if !self.logged {
            app_state.log(&self.name());
            self.logged = true;
        }
        let mut picture = app_state.software();
        for pixel in picture.rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2)
        }
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let (w, h) = (picture.width as i32, picture.height as i32);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let copied = StretchDIBits(
                dc,
                0,
                0,
                w,
                h,
                0,
                0,
                w,
                h,
                Some(picture.rgba.as_ptr().cast()),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            ReleaseDC(Some(self.hwnd), dc);
            ensure!(copied > 0, "DIB copy failed");
        }
        app_state.soft_publish();
        Ok(if capture {
            for pixel in picture.rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2)
            }
            Some(picture)
        } else {
            None
        })
    }
}

fn folder(window: HWND, title: windows::core::PCWSTR) -> Result<Option<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        dialog.SetTitle(title)?;
        if let Err(error) = dialog.Show(Some(window)) {
            if error.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(error.into());
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let file_path = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(file_path?)))
    }
}
fn pick_files(
    window: HWND,
    title: windows::core::PCWSTR,
    multi: bool,
    filters: &[COMDLG_FILTERSPEC],
) -> Result<Vec<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut opts = FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST;
        if multi {
            opts |= FOS_ALLOWMULTISELECT;
        }
        dialog.SetOptions(opts)?;
        dialog.SetTitle(title)?;
        if !filters.is_empty() {
            dialog.SetFileTypes(filters)?;
        }
        if let Err(error) = dialog.Show(Some(window)) {
            if error.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(Vec::new());
            }
            return Err(error.into());
        }
        let results = dialog.GetResults()?;
        let total = results.GetCount()?;
        let mut output = Vec::with_capacity(total as usize);
        for index in 0..total {
            let item = results.GetItemAt(index)?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let file_path = name.to_string();
            CoTaskMemFree(Some(name.0.cast()));
            output.push(PathBuf::from(file_path?));
        }
        Ok(output)
    }
}
fn work_area(window: Option<HWND>) -> RECT {
    unsafe {
        if let Some(window) = window {
            let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
            let mut monitorinfo = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(monitor, &mut monitorinfo).as_bool() {
                return monitorinfo.rcWork;
            }
        }
        let mut area = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut area as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_err()
            || area.right <= area.left
            || area.bottom <= area.top
        {
            area = RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            };
        }
        area
    }
}
fn shell_open(window: HWND, target: &HSTRING, failure: &'static str) -> Result<()> {
    unsafe {
        ensure!(
            ShellExecuteW(Some(window), w!("open"), target, None, None, SW_SHOW).0 as usize > 32,
            failure
        );
    }
    Ok(())
}
fn motion() -> bool {
    let mut enabled = 1i32;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut i32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    enabled == 0
}
fn handle(app_state: &mut AppState, window: HWND, effect: Result<Action>) -> Option<Action> {
    let result = (|| -> Result<Option<Action>> {
        match effect? {
            Action::None => {}
            Action::Pick => {
                if let Some(dir) = folder(window, w!("Select game folder"))
                    .context("Could not open folder picker")?
                {
                    app_state.choose(dir)?;
                }
            }
            Action::PickCache => {
                if let Some(dir) = folder(window, w!("Select shader cache folder"))
                    .context("Could not open folder picker")?
                {
                    app_state.choose_cache_dir(dir)?;
                }
            }
            Action::PickSave => {
                if let Some(dir) = folder(window, w!("Select a folder with saves"))
                    .context("Could not open folder picker")?
                {
                    app_state.import_saves_from(dir)?;
                }
            }
            Action::PickModFiles => {
                let filters = [
                    COMDLG_FILTERSPEC {
                        pszName: w!("Supported Mods"),
                        pszSpec: w!(
                            "*.zip;*.luau;*.lua;*.asi;*.dll;*.addon64;*.addon;*.ini;*.zdr;*.ztd;*.zft;*.zcd;*.zdd;*.zbn;*.zmap;*.ztyp;*.zmt;*.mrf;*.meta;*.ymt;*.pso"
                        ),
                    },
                    COMDLG_FILTERSPEC {
                        pszName: w!("All Files"),
                        pszSpec: w!("*.*"),
                    },
                ];
                let files = pick_files(
                    window,
                    w!("Select mod files or .zip archives"),
                    true,
                    &filters,
                )
                .context("Could not open mod file picker")?;
                if !files.is_empty() {
                    app_state.import_mods(files)?;
                }
            }
            Action::PickViseZip => {
                let filters = [COMDLG_FILTERSPEC {
                    pszName: w!("VISE Runner Bundle (.zip)"),
                    pszSpec: w!("*.zip"),
                }];
                let files = pick_files(
                    window,
                    w!("Select VISE Runner Bundle .zip"),
                    false,
                    &filters,
                )
                .context("Could not open VISE archive picker")?;
                if let Some(zip_path) = files.into_iter().next() {
                    app_state.install_vise_zip(zip_path)?;
                }
            }
            Action::PickMfgUnlocker => {
                let filters = [
                    COMDLG_FILTERSPEC {
                        pszName: w!("MFG Unlocker (*.dll;*.zip)"),
                        pszSpec: w!("*.dll;*.zip"),
                    },
                    COMDLG_FILTERSPEC {
                        pszName: w!("DLL files (*.dll)"),
                        pszSpec: w!("*.dll"),
                    },
                    COMDLG_FILTERSPEC {
                        pszName: w!("ZIP archives (*.zip)"),
                        pszSpec: w!("*.zip"),
                    },
                ];
                let files = pick_files(
                    window,
                    w!("Select MFG Unlocker DLL or ZIP"),
                    false,
                    &filters,
                )
                .context("Could not open the MFG Unlocker file picker")?;
                if let Some(file_path) = files.into_iter().next() {
                    app_state.install_mfg_unlocker_file(file_path)?;
                }
            }
            Action::PickPresetImport => {
                let filters = [
                    COMDLG_FILTERSPEC {
                        pszName: w!("Velo Presets (.toml)"),
                        pszSpec: w!("*.toml"),
                    },
                    COMDLG_FILTERSPEC {
                        pszName: w!("All Files"),
                        pszSpec: w!("*.*"),
                    },
                ];
                let files = pick_files(window, w!("Import preset (.toml)"), false, &filters)
                    .context("Could not open preset picker")?;
                if let Some(preset_path) = files.into_iter().next() {
                    app_state.import_preset_file(preset_path)?;
                }
            }
            Action::Reveal(file_path) => {
                Command::new("explorer.exe")
                    .arg("/select,")
                    .arg(file_path)
                    .spawn()
                    .context("Could not open the report folder")?;
            }
            Action::Open(file_path) => shell_open(
                window,
                &HSTRING::from(file_path.as_path()),
                "Could not open the file or folder",
            )?,
            Action::DeveloperMode => shell_open(
                window,
                &HSTRING::from("ms-settings:developers"),
                "Could not open Windows Developer Mode settings",
            )?,
            Action::PagefileSettings => shell_open(
                window,
                &HSTRING::from("SystemPropertiesPerformance.exe"),
                "Could not open the Windows performance options",
            )?,
            Action::PowerSettings => shell_open(
                window,
                &HSTRING::from("ms-settings:powersleep"),
                "Could not open Windows Power settings",
            )?,
            Action::Draft(url) => {
                shell_open(window, &HSTRING::from(url), "Could not open your browser")?
            }
            Action::Hide => unsafe {
                let _ = ShowWindow(window, SW_MINIMIZE);
            },
            Action::Restore => unsafe {
                let _ = ShowWindow(window, SW_RESTORE);
                let _ = SetForegroundWindow(window);
            },
            Action::Play => {
                ensure!(!app_state.busy(), "Wait for the current operation");
                app_state.preflight()?;
                let child = handoff(app_state.root(), &app_state.hw).context(GameStart)?;
                app_state.begin_launch(Box::new(child));
            }
            Action::Restart(executable) => return Ok(Some(Action::Restart(executable))),
            Action::Quit => return Ok(Some(Action::Quit)),
        }
        Ok(None)
    })();
    match result {
        Ok(action) => action,
        Err(error) => {
            app_state.log(&format!("Action failed: {error:#}"));
            app_state.toast(format!("{error:#}"), None);
            None
        }
    }
}
struct View {
    app: AppState,
    surface: Surface,
    spec: OutputSpec,
    last_error: Option<String>,
    exit: CloseGate,
}
impl View {
    fn dispatch(&mut self, event: Event) -> Option<Action> {
        if self.exit.closing() {
            return None;
        }
        let this_app = &mut self.app;
        let effect = match event {
            Event::Input(this_input) => this_app.input(this_input),
            Event::Activated => {
                this_app.activated();
                return None;
            }
            Event::Settings => {
                this_app.refresh_developer_mode();
                this_app.os_reduce = motion();
                this_app
                    .refresh_display(discover::hardware())
                    .map(|_| Action::None)
            }
            Event::Clear(leave) => {
                this_app.clear_pointer(leave);
                return None;
            }
            Event::Dirty => return None,
            Event::Close => Ok(Action::Quit),
        };
        self.finish(effect)
    }
    fn finish(&mut self, effect: Result<Action>) -> Option<Action> {
        let act = handle(&mut self.app, self.surface.hwnd, effect)?;
        self.exit
            .request(&mut self.app, act, relaunch_launcher)
            .then_some(Action::Quit)
    }
    fn render(&mut self, is_dirty: bool) -> bool {
        let window = self.surface.hwnd;
        let frame = (|| -> Result<bool> {
            let mut area = RECT::default();
            unsafe {
                GetClientRect(window, &mut area).context("Cannot read window size")?;
                if IsIconic(window).as_bool() || area.right <= 0 || area.bottom <= 0 {
                    return Ok(false);
                }
                if let Some(this_chain) = &mut self.surface.chain
                    && this_chain.occluded
                    && let Destination::Window(swap) = &this_chain.swap
                {
                    let test = swap.Present(0, DXGI_PRESENT_TEST);
                    test.ok()?;
                    this_chain.occluded = test == DXGI_STATUS_OCCLUDED;
                    if this_chain.occluded {
                        return Ok(false);
                    }
                }
            }
            let size = (area.right as u32, area.bottom as u32);
            if size != (self.spec.width, self.spec.height) {
                self.spec = self.spec.resized(size.0, size.1);
            }
            if is_dirty || self.app.tick() {
                self.app.paint(self.spec)?;
                self.surface.draw(&mut self.app, false)?;
            }
            Ok(true)
        })();
        match frame {
            Ok(visible) => {
                self.last_error = None;
                visible
            }
            Err(error) => {
                self.paint_error(error);
                false
            }
        }
    }
    fn paint_error(&mut self, error: anyhow::Error) {
        if Surface::gpu_failure(&error) {
            self.surface.recover(&mut self.app, &error);
            return;
        }
        let reason = format!("{error:#}");
        if self.last_error.as_deref() == Some(reason.as_str()) {
            return;
        }
        self.app.log(&format!("Paint failed: {reason}"));
        self.app
            .toast(format!("Could not draw window · {reason}"), None);
        self.last_error = Some(reason);
    }
}
fn buttons(current_state: &XINPUT_STATE) -> u16 {
    let padding = &current_state.Gamepad;
    let (x, y) = (padding.sThumbLX as i32, padding.sThumbLY as i32);
    padding.wButtons
        | if x.abs().max(y.abs()) < 12000 {
            0
        } else if x.abs() > y.abs() {
            if x < 0 { 4 } else { 8 }
        } else if y < 0 {
            2
        } else {
            1
        }
}
fn interact(root: &Path) -> Result<()> {
    let mut app = AppState::open(root, core::state_dir()?.join("art"), false)?;
    app.os_reduce = motion();
    QUEUE.with_borrow_mut(VecDeque::clear);
    let surface = Surface::new(false)?;
    let window = surface.hwnd;
    let current_state = Rc::new(RefCell::new(View {
        app,
        surface,
        spec: OutputSpec::new(0, 0, 0),
        last_error: None,
        exit: CloseGate::default(),
    }));
    VIEW.with_borrow_mut(|v| *v = Rc::downgrade(&current_state));
    let mut padding = 0u16;
    let mut next_padding = Instant::now();
    let mut repeat = next_padding;
    let mut is_dirty = true;
    unsafe {
        'events: loop {
            let mut msg = MSG::default();
            for _ in 0..64 {
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                if msg.message == WM_QUIT {
                    send(Event::Close)
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let mut this_state = current_state.borrow_mut();
            while let Some(event) = QUEUE.with_borrow_mut(VecDeque::pop_front) {
                is_dirty = true;
                if this_state.dispatch(event).is_some() {
                    break 'events;
                }
            }
            let current_time = Instant::now();
            let active = GetForegroundWindow() == window;
            if active && current_time >= next_padding && !this_state.exit.closing() {
                let mut input = XINPUT_STATE::default();
                let connected = (0..4).any(|index| XInputGetState(index, &mut input) == 0);
                let b = if connected { buttons(&input) } else { 0 };
                let mut pressed = b & !padding;
                if b & 15 != padding & 15 {
                    repeat = current_time + Duration::from_millis(380)
                } else if current_time >= repeat {
                    pressed |= b & 15;
                    repeat = current_time + Duration::from_millis(105)
                }
                padding = b;
                for bit in [1, 2, 4, 8, 256, 512, 4096, 8192, 16384, 32768] {
                    if pressed & bit != 0 {
                        if this_state.dispatch(Event::Input(Input::Pad(bit))).is_some() {
                            break 'events;
                        }
                        is_dirty = true;
                    }
                }
                next_padding =
                    current_time + Duration::from_millis(if connected { 24 } else { 900 });
            }
            is_dirty |= this_state.app.check_game_owner();
            if this_state.app.polling() {
                let effect = this_state.app.poll();
                if !this_state.exit.closing() && this_state.finish(effect).is_some() {
                    break 'events;
                }
                is_dirty = true;
            }
            let resource_view = &mut *this_state;
            if resource_view
                .exit
                .settle(&mut resource_view.app, relaunch_launcher)
            {
                break 'events;
            }
            let visible = this_state.render(is_dirty);
            is_dirty = false;
            let mut wait = if !visible
                || this_state
                    .surface
                    .chain
                    .as_ref()
                    .is_some_and(|this_chain| this_chain.occluded)
            {
                is_dirty = true;
                250
            } else if this_state.app.animate {
                if this_state.surface.tier == 0
                    && this_state
                        .surface
                        .chain
                        .as_ref()
                        .is_some_and(|this_chain| !this_chain.latency.is_invalid())
                {
                    0
                } else {
                    16
                }
            } else if this_state.app.polling() {
                60
            } else if this_state.app.tick() {
                150
            } else {
                u32::MAX
            };
            wait = wait.min(750);
            if active {
                wait = wait.min(
                    next_padding
                        .saturating_duration_since(Instant::now())
                        .as_millis() as u32
                        + 1,
                )
            }
            drop(this_state);
            if QUEUE.with_borrow(VecDeque::is_empty) {
                MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
    VIEW.with_borrow_mut(|v| *v = Weak::new());
    drop(current_state);
    Ok(())
}
fn handoff(root: &Path, hardware: &discover::Hardware) -> Result<Child> {
    let executable = env::current_exe()?;
    Ok(Command::new(executable)
        .args(["--play", "--hardware"])
        .arg(serde_json::to_string(hardware)?)
        .env("VELO_LAUNCHER_PARENT", "1")
        .current_dir(root)
        .spawn()?)
}
pub fn run(root: &Path) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = interact(root);
    unsafe { CoUninitialize() }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, thread::sleep};
    use windows::Win32::System::{ProcessStatus::*, Threading::*};
    #[test]
    fn stick_deadzone() {
        let mut xinput_state = XINPUT_STATE::default();
        xinput_state.Gamepad.sThumbLX = 8000;
        assert_eq!(buttons(&xinput_state), 0);
        xinput_state.Gamepad.sThumbLY = i16::MIN;
        assert_eq!(buttons(&xinput_state), 2);
        xinput_state.Gamepad.sThumbLX = 20000;
        xinput_state.Gamepad.sThumbLY = 3000;
        assert_eq!(buttons(&xinput_state), 8);
    }
    #[test]
    fn wndproc_and_recovery() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let app = AppState::open(scratch.path(), scratch.path().join("art"), false)?;
        let surface = Surface::new(true)?;
        let window = surface.hwnd;
        let mut resource_view = View {
            app,
            surface,
            spec: OutputSpec::new(0, 0, 0),
            last_error: None,
            exit: CloseGate::default(),
        };
        QUEUE.with_borrow_mut(VecDeque::clear);
        unsafe {
            for (notice, w) in [
                (WM_SIZE, 0),
                (WM_SETTINGCHANGE, 0),
                (WM_DISPLAYCHANGE, 0),
                (WM_MOUSEWHEEL, 120 << 16),
                (WM_MOUSELEAVE, 0),
                (WM_CAPTURECHANGED, 0),
                (WM_KILLFOCUS, 0),
                (WM_SETFOCUS, 0),
                (WM_CHAR, 0xd83d),
                (WM_CHAR, 0xde80),
            ] {
                SendMessageW(window, notice, Some(WPARAM(w)), None);
            }
        }
        let events = QUEUE.with_borrow_mut(std::mem::take);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Input(Input::Char('🚀'))))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Input(Input::Wheel(1.))))
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Settings))
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Clear(_)))
                .count(),
            3
        );
        assert!(events.iter().any(|e| matches!(e, Event::Activated)));
        for event in events {
            assert!(resource_view.dispatch(event).is_none())
        }
        assert!(
            resource_view
                .finish(Err(anyhow::anyhow!("Browser unavailable")))
                .is_none()
        );
        assert!(resource_view.app.tick());
        resource_view.surface.tier = 0;
        for expected in [0, 1] {
            resource_view.paint_error(windows::core::Error::from(DXGI_ERROR_DEVICE_RESET).into());
            assert_eq!(resource_view.surface.tier, expected);
        }
        resource_view.paint_error(anyhow::anyhow!("Rejected UI packet"));
        resource_view.paint_error(anyhow::anyhow!("Rejected UI packet"));
        resource_view.paint_error(anyhow::anyhow!("DXGI wait timeout"));
        assert!(resource_view.app.tick() && resource_view.surface.tier == 1);
        let log = fs::read_to_string(scratch.path().join("logs/launcher.log"))?;
        assert_eq!(log.matches("Paint failed: Rejected UI packet").count(), 1);
        let shared = Rc::new(RefCell::new(resource_view));
        VIEW.with_borrow_mut(|w| *w = Rc::downgrade(&shared));
        unsafe { SendMessageW(window, WM_ENTERSIZEMOVE, None, None) };
        assert!(shared.borrow().app.live_resize);
        unsafe { SendMessageW(window, WM_EXITSIZEMOVE, None, None) };
        assert!(!shared.borrow().app.live_resize);
        VIEW.with_borrow_mut(|w| *w = Weak::new());
        let mut nested = Rc::into_inner(shared).unwrap().into_inner();
        let area = work_area(Some(window));
        assert!(area.right > area.left && area.bottom > area.top);
        assert_eq!(nested.dispatch(Event::Close), Some(Action::Quit));
        Ok(())
    }
    #[test]
    fn paint_errors_keep_tier() {
        assert!(!Surface::gpu_failure(&anyhow::anyhow!(
            "Rejected UI packet"
        )));
        assert!(Surface::transient(&anyhow::anyhow!("DXGI wait timeout")));
        assert!(!Surface::transient(&anyhow::anyhow!(
            "CreateSwapChainForHwnd failed"
        )));
        assert!(!Surface::transient(
            &windows::core::Error::from(E_NOINTERFACE).into()
        ));
        assert!(!Surface::gpu_failure(
            &windows::core::Error::from(DXGI_ERROR_WAIT_TIMEOUT).into()
        ));
        assert!(Surface::gpu_failure(
            &windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED).into()
        ));
    }
    #[test]
    #[ignore = "requires isolated output of tools/play-fixture.sh in VELO_SIGNED_ROOT"]
    fn signed_play_handoff() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("VELO_SIGNED_ROOT").context("signed fixture")?);
        ensure!(
            root.join("launcher-manifest.json.sig").is_file()
                && root.join("title.exe").metadata()?.len() == 0
        );
        fs::write(root.join("game-dir.txt"), root.to_str().unwrap())?;
        let marker = root.join("logs/child-started");
        if marker.exists() {
            fs::remove_file(&marker)?;
        }
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                let _ = self.0.kill();
            }
        }
        let mut gui = KillOnDrop(
            std::process::Command::new(root.join("velo-launcher.exe"))
                .current_dir(&root)
                .env("VELO_TEST_REMOVE", "old")
                .env("VELO_TEXTURE_BIAS", "0.75")
                .env("VELO_CORES", "title")
                .env("VELO_UNKNOWN_PARENT", "old")
                .spawn()?,
        );
        let begin = Instant::now();
        let window = loop {
            ensure!(begin.elapsed().as_secs() < 15, "No launcher window");
            if let Ok(hwnd) = unsafe { FindWindowW(w!("VeloLauncherWindow"), None) } {
                let mut pid = 0;
                unsafe {
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                }
                if pid == gui.0.id() {
                    break hwnd;
                }
            }
            sleep(Duration::from_millis(50));
        };
        sleep(Duration::from_millis(1100));
        unsafe {
            for (w, h) in [(1280, 800), (1024, 680)] {
                let mut area = RECT {
                    right: w,
                    bottom: h,
                    ..Default::default()
                };
                AdjustWindowRectExForDpi(
                    &mut area,
                    WS_OVERLAPPEDWINDOW,
                    false,
                    WINDOW_EX_STYLE(0),
                    GetDpiForWindow(window),
                )?;
                SetWindowPos(
                    window,
                    None,
                    0,
                    0,
                    area.right - area.left,
                    area.bottom - area.top,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )?;
                sleep(Duration::from_millis(500));
                GetClientRect(window, &mut area)?;
                println!("client {}x{}", area.right, area.bottom);
                ensure!(
                    (area.right, area.bottom) == (w, h),
                    "client {}x{}",
                    area.right,
                    area.bottom
                );
            }
            for (notice, w) in [
                (WM_MOUSEWHEEL, 120 << 16),
                (WM_MOUSELEAVE, 0),
                (WM_CHAR, 0xd83d),
                (WM_CHAR, 0xde80),
                (WM_MOUSEWHEEL, 0xff88 << 16),
            ] {
                PostMessageW(Some(window), notice, WPARAM(w), LPARAM(0))?;
            }
            sleep(Duration::from_millis(300));
            for notice in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
                PostMessageW(Some(window), notice, WPARAM(0), LPARAM((354 << 16) | 158))?;
            }
        }
        let mut sys = sysinfo::System::new();
        let supervisor = loop {
            ensure!(
                gui.0.try_wait()?.is_none(),
                "GUI exited instead of supervising the launch"
            );
            ensure!(begin.elapsed().as_secs() < 24, "GUI failed to hand off");
            sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
            let child = sys.processes().values().find(|item| {
                item.parent()
                    .is_some_and(|identifier| identifier.as_u32() == gui.0.id())
                    && item.name().eq_ignore_ascii_case("velo-launcher.exe")
            });
            if let Some(child) = child {
                break child.pid().as_u32();
            }
            sleep(Duration::from_millis(25));
        };
        while !marker.is_file() {
            ensure!(begin.elapsed().as_secs() < 30, "mock game never started");
            ensure!(
                gui.0.try_wait()?.is_none(),
                "GUI exited before the game started"
            );
            sleep(Duration::from_millis(25));
        }
        sleep(Duration::from_millis(350));
        let child_environment = fs::read_to_string(&marker)?;
        ensure!(
            child_environment
                .lines()
                .any(|text_line| text_line == "bias=0.75")
        );
        ensure!(
            child_environment
                .lines()
                .any(|text_line| text_line == "cores=title")
        );
        unsafe {
            let p = OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
                false,
                supervisor,
            )?;
            let mut modules = [HMODULE::default(); 1024];
            let mut raw_bytes = 0;
            EnumProcessModules(
                p,
                modules.as_mut_ptr(),
                size_of_val(&modules) as u32,
                &mut raw_bytes,
            )?;
            ensure!(raw_bytes > 0 && raw_bytes as usize <= size_of_val(&modules));
            let mut forbidden = vec![];
            for &module in modules
                .iter()
                .take(raw_bytes as usize / size_of::<HMODULE>())
            {
                let mut name = [0u16; 512];
                let n = GetModuleBaseNameW(p, Some(module), &mut name);
                ensure!(n > 0);
                let name = String::from_utf16_lossy(&name[..n as usize]).to_ascii_lowercase();
                if [
                    "d3d12",
                    "dxgi",
                    "nvwgf2umx",
                    "nvldumdx",
                    "xinput",
                    "amdxx",
                    "atidxx",
                    "igd12",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                {
                    forbidden.push(name)
                }
            }
            let cpu = || -> Result<u64> {
                let mut times = [FILETIME::default(); 4];
                GetProcessTimes(
                    p,
                    &mut times[0],
                    &mut times[1],
                    &mut times[2],
                    &mut times[3],
                )?;
                Ok(times[2..]
                    .iter()
                    .map(|time| ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64)
                    .sum())
            };
            let mut process_memory_counters = PROCESS_MEMORY_COUNTERS::default();
            GetProcessMemoryInfo(
                p,
                &mut process_memory_counters,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )?;
            let rss = process_memory_counters.WorkingSetSize;
            let cpu_result = cpu()?;
            sleep(Duration::from_millis(1500));
            let delta = cpu()? - cpu_result;
            ensure!(WaitForSingleObject(p, 0) == WAIT_TIMEOUT);
            ensure!(WaitForSingleObject(p, 12000) == WAIT_OBJECT_0);
            let mut code = 0;
            GetExitCodeProcess(p, &mut code)?;
            CloseHandle(p)?;
            println!(
                "GUI {} supervising, --play {supervisor} modules={} forbidden={forbidden:?} working_set={rss} CPU_100ns={delta} elapsed=1500ms exit={code}",
                gui.0.id(),
                raw_bytes as usize / size_of::<HMODULE>()
            );
            ensure!(forbidden.is_empty() && rss <= 3 * 1024 * 1024 && delta == 0 && code == 37);
        }
        sleep(Duration::from_millis(500));
        ensure!(
            gui.0.try_wait()?.is_none() && unsafe { IsWindow(Some(window)) }.as_bool(),
            "GUI did not outlive the game"
        );
        let closing = Instant::now();
        while gui.0.try_wait()?.is_none() {
            ensure!(
                closing.elapsed().as_secs() < 10,
                "GUI ignored Close after the game exited"
            );
            unsafe {
                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            sleep(Duration::from_millis(250));
        }
        ensure!(gui.0.wait()?.success());
        Ok(())
    }
}
