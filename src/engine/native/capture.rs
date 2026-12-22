use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;

const POOL: usize = 8;

struct Slot {
    tex: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    free: Arc<AtomicBool>,
}

pub struct Capture {
    pub device: ID3D11Device,
    pub luid: LUID,
    pub width: u32,
    pub height: u32,
    ctx: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dupl: Option<IDXGIOutputDuplication>,
    latest: ID3D11Texture2D,
    vctx: ID3D11VideoContext,
    vproc: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    pool: Vec<Slot>,
    next: usize,
    pub have_frame: bool,
}

fn e(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |err| format!("{what}: {err}")
}

fn find_primary() -> Result<(IDXGIAdapter1, IDXGIOutput), String> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(e("DXGI factory"))?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                let d = output.GetDesc().map_err(e("DXGI output desc"))?;
                let c = d.DesktopCoordinates;
                if d.AttachedToDesktop.as_bool() && c.left == 0 && c.top == 0 {
                    return Ok((adapter, output));
                }
                o += 1;
            }
            a += 1;
        }
    }
    Err("main display not found".into())
}

/// Pixel size of the display the native engine records (for the UI summary); None when it cannot be found.
pub fn primary_size() -> Option<(u32, u32)> {
    let (_, output) = find_primary().ok()?;
    let c = unsafe { output.GetDesc() }.ok()?.DesktopCoordinates;
    Some(((c.right - c.left).max(0) as u32, (c.bottom - c.top).max(0) as u32))
}

fn texture(device: &ID3D11Device, w: u32, h: u32, format: DXGI_FORMAT) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }.map_err(e("create texture"))?;
    t.ok_or_else(|| "create texture returned nothing".to_string())
}

/// Wait between looks at an unchanged desktop. Only the newest picture at a frame deadline counts, so a quarter of a
/// 60 fps frame is often enough (1 ms woke the CPU about 1000 times a second).
const IDLE_POLL: Duration = Duration::from_millis(4);

impl Capture {
    pub fn new() -> Result<Capture, String> {
        let (adapter, output) = find_primary()?;
        let luid = unsafe { adapter.GetDesc1() }.map_err(e("adapter desc"))?.AdapterLuid;
        let base: IDXGIAdapter = adapter.cast().map_err(e("adapter cast"))?;
        let (mut device, mut ctx) = (None, None);
        unsafe {
            D3D11CreateDevice(
                &base,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
        }
        .map_err(e("D3D11 device"))?;
        let (device, ctx) = device.zip(ctx).ok_or("D3D11 device not created")?;
        let mt: ID3D11Multithread = device.cast().map_err(e("D3D11 multithread"))?;
        unsafe { _ = mt.SetMultithreadProtected(true) };
        let output: IDXGIOutput1 = output.cast().map_err(e("IDXGIOutput1"))?;
        let dupl = unsafe { output.DuplicateOutput(&device) }.map_err(e("desktop duplication"))?;
        let dd = unsafe { dupl.GetDesc() };
        let (width, height) = (dd.ModeDesc.Width & !1, dd.ModeDesc.Height & !1);
        let latest = texture(&device, width, height, DXGI_FORMAT_B8G8R8A8_UNORM)?;

        // BGRA -> NV12 on the GPU ourselves: explicit BT.709 limited range, and the encoder gets its native format.
        let vdev: ID3D11VideoDevice = device.cast().map_err(e("ID3D11VideoDevice"))?;
        let vctx: ID3D11VideoContext = ctx.cast().map_err(e("ID3D11VideoContext"))?;
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: rate,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let venum = unsafe { vdev.CreateVideoProcessorEnumerator(&desc) }.map_err(e("video processor enumerator"))?;
        let vproc = unsafe { vdev.CreateVideoProcessor(&venum, 0) }.map_err(e("video processor"))?;
        // Input: full-range RGB. Output: BT.709, 16-235 (bit 2 = matrix, bits 4-5 = nominal range).
        unsafe {
            vctx.VideoProcessorSetStreamColorSpace(&vproc, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
            vctx.VideoProcessorSetOutputColorSpace(&vproc, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) });
        }
        let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut input = None;
        unsafe { vdev.CreateVideoProcessorInputView(&latest, &venum, &in_desc, Some(&mut input)) }.map_err(e("VP input view"))?;
        let input = input.ok_or("VP input view not created")?;
        let pool = (0..POOL)
            .map(|_| {
                let tex = texture(&device, width, height, DXGI_FORMAT_NV12)?;
                let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
                let mut view = None;
                unsafe { vdev.CreateVideoProcessorOutputView(&tex, &venum, &out_desc, Some(&mut view)) }.map_err(e("VP output view"))?;
                Ok(Slot { tex, view: view.ok_or("VP output view not created")?, free: Arc::new(AtomicBool::new(true)) })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Capture { device, luid, width, height, ctx, output, dupl: Some(dupl), latest, vctx, vproc, input, pool, next: 0, have_frame: false })
    }

    /// Lock screen / UAC / mode switches make duplication fail for as long as they last. Keep retrying and let the
    /// caller repeat the last frame; only a resolution change (the encoder cannot follow it) ends the recording.
    // shortcut: a display that never comes back records a frozen frame until the user stops, no timeout.
    fn reconnect(&mut self) -> Result<(), String> {
        if let Ok(d) = unsafe { self.output.DuplicateOutput(&self.device) } {
            let m = unsafe { d.GetDesc() }.ModeDesc;
            if (m.Width & !1, m.Height & !1) != (self.width, self.height) {
                return Err("display mode changed".into());
            }
            self.dupl = Some(d);
        }
        Ok(())
    }

    /// Absorbs desktop updates until `deadline`, keeping the newest in `latest`.
    /// Polls instead of blocking in AcquireNextFrame: a blocking wait held the shared device and starved the
    /// encoder MFT (4K HEVC fell from ~70 fps to ~26 fps).
    pub fn wait_until(&mut self, deadline: Instant) -> Result<(), String> {
        loop {
            let now = Instant::now();
            let Some(dupl) = self.dupl.clone() else {
                self.reconnect()?;
                if self.dupl.is_none() {
                    std::thread::sleep(deadline.saturating_duration_since(now).min(Duration::from_millis(50)));
                }
                if Instant::now() >= deadline {
                    return Ok(());
                }
                continue;
            };
            let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
            match unsafe { dupl.AcquireNextFrame(0, &mut info, &mut res) } {
                Ok(()) => {
                    if let Some(tex) = res.and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                        if info.LastPresentTime != 0 || !self.have_frame {
                            // Region copy: CopyResource silently does nothing if the sizes differ (odd modes).
                            let b = D3D11_BOX { left: 0, top: 0, front: 0, right: self.width, bottom: self.height, back: 1 };
                            unsafe { self.ctx.CopySubresourceRegion(&self.latest, 0, 0, 0, 0, &tex, 0, Some(&b)) };
                            self.have_frame = true;
                        }
                    }
                    unsafe { _ = dupl.ReleaseFrame() };
                }
                Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()).min(IDLE_POLL));
                }
                Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => self.dupl = None,
                Err(err) => return Err(format!("desktop duplication: {err}")),
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
        }
    }

    /// Converts the newest frame into a free NV12 pool texture; `None` when the encoder still holds them all (drop the frame).
    pub fn snapshot(&mut self) -> Result<Option<(ID3D11Texture2D, Arc<AtomicBool>)>, String> {
        let Some(i) = (0..POOL).map(|k| (self.next + k) % POOL).find(|&i| self.pool[i].free.load(Ordering::Acquire)) else {
            return Ok(None);
        };
        self.next = (i + 1) % POOL;
        let slot = &self.pool[i];
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        }];
        let blt = unsafe { self.vctx.VideoProcessorBlt(&self.vproc, &slot.view, 0, &streams) };
        unsafe { std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        blt.map_err(e("video processor blt"))?;
        slot.free.store(false, Ordering::Release);
        Ok(Some((slot.tex.clone(), slot.free.clone())))
    }
}
