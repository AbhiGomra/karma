use anyhow::{Context, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

/// A captured desktop frame in tightly packed BGRA8 format.
#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Raw BGRA bytes (`width * height * 4`).
    pub data: Vec<u8>,
}

/// Hardware-accelerated live screen capture using Windows DXGI Desktop Duplication API.
pub struct DxgiCapturer {
    /// Kept alive for the lifetime of the D3D11 context and DXGI duplication session.
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
}

impl DxgiCapturer {
    /// Initializes DXGI Desktop Duplication on the primary monitor (adapter 0, output 0).
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().context("Failed to create DXGI factory")?;
            let adapter: IDXGIAdapter1 = factory
                .EnumAdapters1(0)
                .context("Failed to enumerate primary DXGI adapter")?;

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];

            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("Failed to create D3D11 device")?;

            let device = device.context("D3D11 device was null")?;
            let context = context.context("D3D11 device context was null")?;

            let output = adapter
                .EnumOutputs(0)
                .context("Failed to enumerate primary monitor output")?;
            let output1: IDXGIOutput1 = output
                .cast()
                .context("Failed to cast IDXGIOutput to IDXGIOutput1")?;

            let duplication = output1
                .DuplicateOutput(&device)
                .context("Failed to start DXGI Desktop Duplication")?;

            let desc = duplication.GetDesc();
            let width = desc.ModeDesc.Width;
            let height = desc.ModeDesc.Height;

            let staging = Self::create_staging_texture(&device, width, height)?;

            Ok(Self {
                _device: device,
                context,
                duplication,
                staging,
                width,
                height,
            })
        }
    }

    /// Creates a CPU-readable staging texture matching the desktop resolution.
    unsafe fn create_staging_texture(
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D> {
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut staging: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&tex_desc, None, Some(&mut staging))
            .context("Failed to create D3D11 staging texture")?;
        staging.context("Staging texture was null")
    }

    /// Captures the next updated frame from the desktop.
    /// Returns `Ok(None)` if the screen did not change before `timeout_ms`.
    pub fn capture_frame(&mut self, timeout_ms: u32) -> Result<Option<Frame>> {
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;

            let result = self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);

            if let Err(err) = result {
                if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(None);
                }
                if err.code() == DXGI_ERROR_ACCESS_LOST {
                    // Display mode changed or secure desktop/UAC appeared; re-initialize.
                    *self = Self::new().context("Failed to recover DXGI duplication session")?;
                    return Ok(None);
                }
                return Err(err).context("AcquireNextFrame failed");
            }

            let frame_res = self.copy_resource_to_frame(resource);
            let _ = self.duplication.ReleaseFrame();
            frame_res
        }
    }

    unsafe fn copy_resource_to_frame(
        &self,
        resource: Option<IDXGIResource>,
    ) -> Result<Option<Frame>> {
        let Some(resource) = resource else {
            return Ok(None);
        };

        let texture: ID3D11Texture2D = resource
            .cast()
            .context("Failed to cast DXGI resource to ID3D11Texture2D")?;

        self.context.CopyResource(&self.staging, &texture);

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.context
            .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .context("Failed to map staging texture for CPU read")?;

        let width = self.width as usize;
        let height = self.height as usize;
        let row_bytes = width * 4;
        let row_pitch = mapped.RowPitch as usize;
        let src_ptr = mapped.pData as *const u8;

        let mut data = vec![0u8; row_bytes * height];
        for y in 0..height {
            let src_row = src_ptr.add(y * row_pitch);
            let dst_row = data.as_mut_ptr().add(y * row_bytes);
            std::ptr::copy_nonoverlapping(src_row, dst_row, row_bytes);
        }

        self.context.Unmap(&self.staging, 0);

        Ok(Some(Frame {
            width: self.width,
            height: self.height,
            data,
        }))
    }
}

/// Quickly checks whether a captured frame is completely black (common on DXGI's first frame).
pub fn is_frame_black(frame: &Frame) -> bool {
    if frame.data.len() < 4 {
        return true;
    }
    let step = (frame.data.len() / 4 / 512).max(1) * 4;
    let mut i = 0;
    while i + 2 < frame.data.len() {
        if frame.data[i] != 0 || frame.data[i + 1] != 0 || frame.data[i + 2] != 0 {
            return false;
        }
        i += step;
    }
    true
}

/// Captures the full primary desktop using GDI `BitBlt` (guaranteed non-blank fallback).
pub fn capture_gdi_fallback() -> Result<Frame> {
    unsafe {
        let width = GetSystemMetrics(SM_CXSCREEN).max(1);
        let height = GetSystemMetrics(SM_CYSCREEN).max(1);
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            anyhow::bail!("GetDC(None) failed");
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.0.is_null() {
            let _ = ReleaseDC(None, screen_dc);
            anyhow::bail!("CreateCompatibleDC failed");
        }
        let bitmap = CreateCompatibleBitmap(screen_dc, width, height);
        if bitmap.0.is_null() {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            anyhow::bail!("CreateCompatibleBitmap failed");
        }

        let old = SelectObject(mem_dc, bitmap);
        let blt_res = BitBlt(mem_dc, 0, 0, width, height, screen_dc, 0, 0, SRCCOPY);

        let mut data = vec![0u8; (width as usize) * (height as usize) * 4];
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative height = top-down BGRA matching DxgiCapturer output.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let rows = GetDIBits(
            mem_dc,
            bitmap,
            0,
            height as u32,
            Some(data.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        blt_res.context("BitBlt failed")?;
        if rows == 0 {
            anyhow::bail!("GetDIBits returned 0 rows");
        }

        Ok(Frame {
            width: width as u32,
            height: height as u32,
            data,
        })
    }
}
