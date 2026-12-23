//! The Windows.Graphics.Capture session of one window. Frames are read back to system memory: ffmpeg takes them through
//! the frame pipe, so this works on the software device too.
use super::{packed_frame, Throttle};
use crate::capture::pacer::{Frame, FrameEvent};
use crate::engine::frame_capture::{FrameCapture, FrameSource};
use crate::engine::CaptureSource;
use crate::settings::Settings;
use std::time::{Duration, Instant};
use windows::core::{factory, Interface};
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
/// A window that draws nothing within this (minimised) cannot be captured this way.
const FIRST_FRAME_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(5);
/// One picture held until it is due, one being drawn, one spare.
const BUFFERS: i32 = 3;

struct WindowFrames {
    hwnd: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    pool_size: SizeInt32,
    session: GraphicsCaptureSession,
    /// The newest picture that has not been read back yet.
    latest: Option<Direct3D11CaptureFrame>,
    throttle: Throttle,
}

// SAFETY: moved to the frame writer thread as a whole and used from one thread at a time; the D3D11 device is
// free-threaded and the immediate context goes with it.
unsafe impl Send for WindowFrames {}

impl Drop for WindowFrames {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The GPU when it can, else WARP: a machine without a GPU driver still composes its windows.
fn device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut last = windows::core::Error::empty();
    for kind in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let (mut device, mut context) = (None, None);
        // SAFETY: both out pointers are valid for the call
        match unsafe { D3D11CreateDevice(None, kind, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)) } {
            Ok(()) => {
                if let Some(made) = device.zip(context) {
                    return Ok(made);
                }
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn open(hwnd: u64, fps: u32) -> windows::core::Result<WindowFrames> {
    let (device, context) = device()?;
    // SAFETY: a D3D11 device is a DXGI device; the call only wraps it
    let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?) }?.cast()?;
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: a stale handle makes the call fail
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(HWND(hwnd as *mut _)) }?;
    let pool_size = item.Size()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, FORMAT, BUFFERS, pool_size)?;
    let session = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsBorderRequired(false); // the yellow frame; older Windows keeps it
    session.StartCapture()?;
    Ok(WindowFrames { hwnd, device, context, winrt, pool, pool_size, session, latest: None, throttle: Throttle::new(fps, Instant::now()) })
}

impl WindowFrames {
    /// The newest picture, once one is due at the recording's rate.
    fn next(&mut self) -> windows::core::Result<Option<Frame>> {
        // taking a frame is cheap, reading it back is not: keep the newest and copy it when it is due
        while let Ok(f) = self.pool.TryGetNextFrame() {
            if let Some(old) = self.latest.replace(f) {
                old.Close()?;
            }
        }
        if self.latest.is_none() || !self.throttle.ready(Instant::now()) {
            return Ok(None);
        }
        let Some(frame) = self.latest.take() else { return Ok(None) };
        let content = frame.ContentSize()?;
        // SAFETY: the surface of a capture frame is backed by a D3D11 texture
        let texture: ID3D11Texture2D = unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface() }?;
        let picture = self.read(&texture, content)?;
        frame.Close()?;
        if content != self.pool_size && content.Width > 0 && content.Height > 0 {
            // the window changed size: later frames come in the new one
            self.pool.Recreate(&self.winrt, FORMAT, BUFFERS, content)?;
            self.pool_size = content;
        }
        Ok(picture)
    }

    fn read(&self, texture: &ID3D11Texture2D, content: SizeInt32) -> windows::core::Result<Option<Frame>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain out parameter
        unsafe { texture.GetDesc(&mut desc) };
        let staging = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
        let mut copy = None;
        // SAFETY: `staging` describes a CPU-readable texture like the source
        unsafe { self.device.CreateTexture2D(&staging, None, Some(&mut copy)) }?;
        let Some(copy) = copy else { return Ok(None) };
        let size = ((content.Width.max(0) as u32).min(desc.Width), (content.Height.max(0) as u32).min(desc.Height));
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: same size and format; the mapping covers RowPitch * Height bytes until Unmap
        unsafe {
            self.context.CopyResource(&copy, texture);
            self.context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let data = std::slice::from_raw_parts(mapped.pData as *const u8, mapped.RowPitch as usize * desc.Height as usize);
            let picture = packed_frame(data, mapped.RowPitch as usize, size);
            self.context.Unmap(&copy, 0);
            Ok(picture)
        }
    }

    fn wait(&mut self, timeout: Duration) -> FrameEvent {
        let until = Instant::now() + timeout;
        loop {
            // SAFETY: only asks whether the handle still names a window
            if !unsafe { IsWindow(Some(HWND(self.hwnd as *mut _))) }.as_bool() {
                return FrameEvent::Ended;
            }
            match self.next() {
                Ok(Some(f)) => return FrameEvent::Frame(f),
                Ok(None) => {}
                Err(e) => {
                    eprintln!("window capture: {e}");
                    return FrameEvent::Ended;
                }
            }
            if Instant::now() >= until {
                return FrameEvent::Timeout;
            }
            std::thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
        }
    }
}

struct Source(std::sync::Mutex<WindowFrames>);

impl FrameSource for Source {
    fn recv(&self, timeout: Duration) -> FrameEvent {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).wait(timeout)
    }
}

/// The window of `s`, capturing. The video has the size of its first picture (made even).
pub fn window_source(s: &Settings) -> Result<FrameCapture, String> {
    let CaptureSource::Window { hwnd } = s.source else { return Err("not a window recording".into()) };
    let mut frames = open(hwnd, s.fps).map_err(|e| format!("cannot capture the window: {e}"))?;
    let FrameEvent::Frame(first) = frames.wait(FIRST_FRAME_WAIT) else { return Err("the window delivered no picture".into()) };
    let size = ((first.w & !1).max(2), (first.h & !1).max(2));
    Ok(FrameCapture { frames: Box::new(Source(std::sync::Mutex::new(frames))), size, first: Some(first), note: None, keepalive: Box::new(()) })
}
