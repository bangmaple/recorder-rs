use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;

const POOL: usize = 8;
const LOST_LIMIT: Duration = Duration::from_secs(5);

pub struct Capture {
    pub device: ID3D11Device,
    pub luid: LUID,
    pub width: u32,
    pub height: u32,
    ctx: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dupl: Option<IDXGIOutputDuplication>,
    lost_since: Option<Instant>,
    latest: ID3D11Texture2D,
    pool: Vec<ID3D11Texture2D>,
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

fn texture(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        ..Default::default()
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut t)) }.map_err(e("create texture"))?;
    t.ok_or_else(|| "create texture returned nothing".to_string())
}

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
        let latest = texture(&device, width, height)?;
        let pool = (0..POOL).map(|_| texture(&device, width, height)).collect::<Result<Vec<_>, _>>()?;
        Ok(Capture { device, luid, width, height, ctx, output, dupl: Some(dupl), lost_since: None, latest, pool, next: 0, have_frame: false })
    }

    fn reconnect(&mut self) -> Result<(), String> {
        let since = *self.lost_since.get_or_insert_with(Instant::now);
        match unsafe { self.output.DuplicateOutput(&self.device) } {
            Ok(d) => {
                self.dupl = Some(d);
                self.lost_since = None;
                Ok(())
            }
            Err(err) if since.elapsed() > LOST_LIMIT => Err(format!("desktop duplication lost: {err}")),
            Err(_) => Ok(()),
        }
    }

    /// Absorbs desktop updates until `deadline`, keeping the newest in `latest`.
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
            let ms = (deadline.saturating_duration_since(now).as_micros() as u32).div_ceil(1000);
            let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
            match unsafe { dupl.AcquireNextFrame(ms, &mut info, &mut res) } {
                Ok(()) => {
                    if let Some(tex) = res.and_then(|r| r.cast::<ID3D11Texture2D>().ok()) {
                        if info.LastPresentTime != 0 || !self.have_frame {
                            unsafe { self.ctx.CopyResource(&self.latest, &tex) };
                            self.have_frame = true;
                        }
                    }
                    unsafe { _ = dupl.ReleaseFrame() };
                }
                Err(err) if err.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                Err(err) if err.code() == DXGI_ERROR_ACCESS_LOST => self.dupl = None,
                Err(err) => return Err(format!("desktop duplication: {err}")),
            }
            if Instant::now() >= deadline {
                return Ok(());
            }
        }
    }

    /// Copies the newest frame into a pooled texture; the pool outlives frames still held by the encoder.
    pub fn snapshot(&mut self) -> ID3D11Texture2D {
        let t = self.pool[self.next].clone();
        self.next = (self.next + 1) % POOL;
        unsafe { self.ctx.CopyResource(&t, &self.latest) };
        t
    }
}
