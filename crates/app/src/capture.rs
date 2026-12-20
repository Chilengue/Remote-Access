//! Captura de um monitor. DXGI não gasta CPU com o ecrã parado; GDI é a
//! alternativa para monitores rodados, máquinas virtuais e falhas de DXGI.
use crate::win::Monitor;
use std::time::{Duration, Instant};
use windows::core::{Interface, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;

struct Dxgi {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    w: usize,
    h: usize,
}

impl Dxgi {
    fn new(m: &Monitor) -> Result<Dxgi> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut a = 0;
            while let Ok(adapter) = factory.EnumAdapters1(a) {
                a += 1;
                let mut o = 0;
                while let Ok(output) = adapter.EnumOutputs(o) {
                    o += 1;
                    let d = output.GetDesc()?;
                    if d.Monitor.0 as isize != m.handle {
                        continue;
                    }
                    if d.Rotation != DXGI_MODE_ROTATION_IDENTITY && d.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
                        return Err(DXGI_ERROR_UNSUPPORTED.into());
                    }
                    let (mut dev, mut ctx) = (None, None);
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut dev),
                        None,
                        Some(&mut ctx),
                    )?;
                    let (dev, ctx) = (dev.ok_or(E_FAIL)?, ctx.ok_or(E_FAIL)?);
                    let dup = output.cast::<IDXGIOutput1>()?.DuplicateOutput(&dev)?;
                    let mode = dup.GetDesc().ModeDesc;
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: mode.Width,
                        Height: mode.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut staging = None;
                    dev.CreateTexture2D(&desc, None, Some(&mut staging))?;
                    return Ok(Dxgi {
                        dev,
                        ctx,
                        dup,
                        staging: staging.ok_or(E_FAIL)?,
                        w: mode.Width as usize,
                        h: mode.Height as usize,
                    });
                }
            }
            Err(DXGI_ERROR_NOT_FOUND.into())
        }
    }

    /// `Ok(false)` quando nada mudou no ecrã durante `wait`.
    fn grab(&mut self, wait: Duration, buf: &mut Vec<u8>) -> Result<bool> {
        unsafe {
            let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None);
            match self.dup.AcquireNextFrame(wait.as_millis() as u32, &mut info, &mut res) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                r => r?,
            }
            let r = (|| {
                // Só o cursor se mexeu.
                if info.LastPresentTime == 0 {
                    return Ok(false);
                }
                self.dev.GetDeviceRemovedReason()?;
                let tex: ID3D11Texture2D = res.ok_or(E_FAIL)?.cast()?;
                self.ctx.CopyResource(&self.staging, &tex);
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                self.ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let row = self.w * 4;
                buf.resize(row * self.h, 0);
                for (y, line) in buf.chunks_exact_mut(row).enumerate() {
                    let src = (map.pData as *const u8).add(y * map.RowPitch as usize);
                    line.copy_from_slice(std::slice::from_raw_parts(src, row));
                }
                self.ctx.Unmap(&self.staging, 0);
                Ok(true)
            })();
            let _ = self.dup.ReleaseFrame();
            r
        }
    }
}

fn gdi(m: &Monitor, buf: &mut Vec<u8>) -> bool {
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: m.w,
                biHeight: -m.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let mut ok = false;
        if let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, bmp.into());
            ok = BitBlt(dc, 0, 0, m.w, m.h, Some(screen), m.x, m.y, SRCCOPY).is_ok();
            if ok {
                let _ = GdiFlush();
                buf.clear();
                buf.extend_from_slice(std::slice::from_raw_parts(bits as *const u8, (m.w * m.h * 4) as usize));
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
        }
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        ok
    }
}

pub struct Capture {
    monitor: Monitor,
    dxgi: Option<Dxgi>,
    retry: Instant,
    first: bool,
    /// Última imagem, BGRA sem espaço entre linhas.
    pub buf: Vec<u8>,
    pub w: usize,
    pub h: usize,
}

impl Capture {
    pub fn new(monitor: Monitor) -> Capture {
        Capture {
            dxgi: Dxgi::new(&monitor).ok(),
            retry: Instant::now() + Duration::from_secs(2),
            first: true,
            buf: Vec::new(),
            w: monitor.w as usize,
            h: monitor.h as usize,
            monitor,
        }
    }

    pub fn uses_dxgi(&self) -> bool {
        self.dxgi.is_some()
    }

    /// Espera até `wait` por uma imagem nova.
    pub fn grab(&mut self, wait: Duration) -> bool {
        if self.dxgi.is_none() && Instant::now() >= self.retry {
            self.retry = Instant::now() + Duration::from_secs(3);
            self.dxgi = Dxgi::new(&self.monitor).ok();
            self.first = true;
        }
        if let Some(d) = &mut self.dxgi {
            // A primeira imagem DXGI pode vir vazia: começar com uma cópia GDI.
            if !std::mem::take(&mut self.first) {
                match d.grab(wait, &mut self.buf) {
                    Ok(changed) => {
                        (self.w, self.h) = (d.w, d.h);
                        return changed;
                    }
                    Err(_) => {
                        self.dxgi = None;
                        self.retry = Instant::now() + Duration::from_millis(500);
                    }
                }
            }
        } else {
            std::thread::sleep(wait.min(Duration::from_millis(40)));
        }
        (self.w, self.h) = (self.monitor.w as usize, self.monitor.h as usize);
        gdi(&self.monitor, &mut self.buf)
    }
}
