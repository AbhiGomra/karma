use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::{anyhow, Context, Result};
use windows::core::{w, HSTRING, Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_ALIGNMENT_CENTER,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, PostMessageW, PostQuitMessage, RegisterClassW, SetWindowPos, ShowWindow,
    TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, MSG, SM_CXSCREEN, SM_CYSCREEN,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNA, ULW_ALPHA, WM_APP, WM_DESTROY,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

const WM_KARMA_RENDER: u32 = WM_APP + 1;
const WM_KARMA_CLOSE: u32 = WM_APP + 2;

/// RGBA color with floating-point channels in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const SKYDIVE_BLUE: Self = Self {
        r: 0.22,
        g: 0.56,
        b: 1.0,
        a: 0.95,
    };
    pub const SKYDIVE_GREEN: Self = Self {
        r: 0.16,
        g: 0.78,
        b: 0.45,
        a: 0.95,
    };
    pub const SKYDIVE_AMBER: Self = Self {
        r: 1.0,
        g: 0.68,
        b: 0.12,
        a: 0.95,
    };
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    fn to_d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F {
            r: self.r,
            g: self.g,
            b: self.b,
            a: self.a,
        }
    }
}

/// Visual on-screen overlay annotation rendered with Direct2D & DirectWrite.
#[derive(Debug, Clone)]
pub enum Annotation {
    HighlightBox {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Rgba,
        label: Option<String>,
    },
    Circle {
        cx: f32,
        cy: f32,
        radius: f32,
        color: Rgba,
        label: Option<String>,
    },
    Arrow {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        color: Rgba,
        label: Option<String>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        color: Rgba,
    },
}

/// Thread-safe handle to control the click-through always-on-top overlay window.
pub struct OverlayHandle {
    hwnd: isize,
    state: Arc<Mutex<Vec<Annotation>>>,
    thread: Option<JoinHandle<()>>,
    pub width: i32,
    pub height: i32,
}

impl OverlayHandle {
    /// Spawns a dedicated Win32 thread hosting the click-through transparent overlay.
    pub fn spawn() -> Result<Self> {
        let state = Arc::new(Mutex::new(Vec::<Annotation>::new()));
        let state_bg = Arc::clone(&state);
        let (tx, rx) = mpsc::channel::<Result<(isize, i32, i32)>>();

        let thread = thread::spawn(move || {
            if let Err(err) = run_overlay_thread(state_bg, tx.clone()) {
                let _ = tx.send(Err(err));
            }
        });

        let (hwnd, width, height) = rx
            .recv()
            .context("Overlay thread exited before reporting window handle")??;

        Ok(Self {
            hwnd,
            state,
            thread: Some(thread),
            width,
            height,
        })
    }

    /// Replaces all visible annotations and triggers an immediate redraw.
    pub fn set_annotations(&self, annotations: Vec<Annotation>) -> Result<()> {
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| anyhow!("Overlay state mutex poisoned"))?;
            *guard = annotations;
        }
        unsafe {
            let _ = PostMessageW(HWND(self.hwnd as *mut _), WM_KARMA_RENDER, WPARAM(0), LPARAM(0));
        }
        Ok(())
    }

    /// Clears all annotations from the screen immediately.
    pub fn clear(&self) -> Result<()> {
        self.set_annotations(Vec::new())
    }

    /// Gracefully closes the overlay window and joins its thread.
    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = PostMessageW(HWND(self.hwnd as *mut _), WM_KARMA_CLOSE, WPARAM(0), LPARAM(0));
            }
            self.hwnd = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for OverlayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct LayeredSurface {
    hdc: HDC,
    bitmap: HBITMAP,
    old_obj: windows::Win32::Graphics::Gdi::HGDIOBJ,
    width: i32,
    height: i32,
}

impl LayeredSurface {
    unsafe fn new(width: i32, height: i32) -> Result<Self> {
        let hdc = CreateCompatibleDC(None);
        if hdc.0.is_null() {
            return Err(anyhow!("CreateCompatibleDC failed"));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative height creates a top-down DIB matching Direct2D coordinates.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .context("CreateDIBSection failed")?;
        let old_obj = SelectObject(hdc, bitmap);

        Ok(Self {
            hdc,
            bitmap,
            old_obj,
            width,
            height,
        })
    }
}

impl Drop for LayeredSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.hdc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.hdc);
        }
    }
}

struct Renderer {
    _d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    text_format: IDWriteTextFormat,
    rt: ID2D1DCRenderTarget,
    surface: LayeredSurface,
}

impl Renderer {
    unsafe fn new(width: i32, height: i32) -> Result<Self> {
        let d2d_factory: ID2D1Factory =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .context("Failed to create Direct2D factory")?;

        let dwrite_factory: IDWriteFactory =
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .context("Failed to create DirectWrite factory")?;

        let text_format = dwrite_factory
            .CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                16.0,
                w!("en-us"),
            )
            .context("Failed to create DirectWrite text format")?;
        let _ = text_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);

        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };

        let rt = d2d_factory
            .CreateDCRenderTarget(&props)
            .context("Failed to create Direct2D DC render target")?;

        let surface = LayeredSurface::new(width, height)?;

        Ok(Self {
            _d2d_factory: d2d_factory,
            dwrite_factory,
            text_format,
            rt,
            surface,
        })
    }

    unsafe fn render(&self, hwnd: HWND, annotations: &[Annotation]) -> Result<()> {
        let rect = RECT {
            left: 0,
            top: 0,
            right: self.surface.width,
            bottom: self.surface.height,
        };
        self.rt
            .BindDC(self.surface.hdc, &rect)
            .context("Direct2D BindDC failed")?;

        self.rt.BeginDraw();
        self.rt.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));

        for ann in annotations {
            self.draw_annotation(ann)?;
        }

        self.rt
            .EndDraw(None, None)
            .context("Direct2D EndDraw failed")?;

        let src_pt = POINT { x: 0, y: 0 };
        let dst_pt = POINT { x: 0, y: 0 };
        let size = SIZE {
            cx: self.surface.width,
            cy: self.surface.height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&dst_pt),
            Some(&size),
            self.surface.hdc,
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
        .context("UpdateLayeredWindow failed")?;

        Ok(())
    }

    unsafe fn brush(&self, color: Rgba) -> Result<ID2D1SolidColorBrush> {
        let rt: ID2D1RenderTarget = self.rt.cast()?;
        Ok(rt.CreateSolidColorBrush(&color.to_d2d(), None)?)
    }

    unsafe fn draw_annotation(&self, ann: &Annotation) -> Result<()> {
        match ann {
            Annotation::HighlightBox {
                x,
                y,
                width,
                height,
                color,
                label,
            } => {
                let stroke = self.brush(*color)?;
                let fill = self.brush(Rgba::new(color.r, color.g, color.b, 0.12))?;
                let rrect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: *x,
                        top: *y,
                        right: x + width,
                        bottom: y + height,
                    },
                    radiusX: 10.0,
                    radiusY: 10.0,
                };
                self.rt.FillRoundedRectangle(&rrect, &fill);
                self.rt.DrawRoundedRectangle(&rrect, &stroke, 3.0, None);

                if let Some(text) = label {
                    self.draw_pill_label(*x + *width * 0.5, *y - 22.0, text, *color)?;
                }
            }
            Annotation::Circle {
                cx,
                cy,
                radius,
                color,
                label,
            } => {
                let glow = self.brush(Rgba::new(color.r, color.g, color.b, 0.25))?;
                let stroke = self.brush(*color)?;
                let ellipse = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: *cx, y: *cy },
                    radiusX: *radius,
                    radiusY: *radius,
                };
                self.rt.DrawEllipse(&ellipse, &glow, 10.0, None);
                self.rt.DrawEllipse(&ellipse, &stroke, 3.5, None);

                if let Some(text) = label {
                    self.draw_pill_label(*cx, *cy + *radius + 26.0, text, *color)?;
                }
            }
            Annotation::Arrow {
                from_x,
                from_y,
                to_x,
                to_y,
                color,
                label,
            } => {
                let brush = self.brush(*color)?;
                let start = D2D_POINT_2F {
                    x: *from_x,
                    y: *from_y,
                };
                let end = D2D_POINT_2F { x: *to_x, y: *to_y };
                self.rt.DrawLine(start, end, &brush, 4.0, None);

                // Draw arrowhead wings
                let dx = to_x - from_x;
                let dy = to_y - from_y;
                let angle = dy.atan2(dx);
                let head_len = 18.0_f32;
                let spread = 0.5_f32;

                let left = D2D_POINT_2F {
                    x: to_x - head_len * (angle - spread).cos(),
                    y: to_y - head_len * (angle - spread).sin(),
                };
                let right = D2D_POINT_2F {
                    x: to_x - head_len * (angle + spread).cos(),
                    y: to_y - head_len * (angle + spread).sin(),
                };
                self.rt.DrawLine(end, left, &brush, 4.0, None);
                self.rt.DrawLine(end, right, &brush, 4.0, None);

                if let Some(text) = label {
                    self.draw_pill_label(*from_x, *from_y - 24.0, text, *color)?;
                }
            }
            Annotation::Text { x, y, text, color } => {
                self.draw_pill_label(*x, *y, text, *color)?;
            }
        }
        Ok(())
    }

    unsafe fn draw_pill_label(&self, cx: f32, cy: f32, text: &str, accent: Rgba) -> Result<()> {
        let wide = HSTRING::from(text);
        let text_slice = wide.as_wide();
        let layout = self
            .dwrite_factory
            .CreateTextLayout(text_slice, &self.text_format, 600.0, 40.0)?;

        let mut metrics = Default::default();
        layout.GetMetrics(&mut metrics)?;
        let pad_x = 14.0_f32;
        let pad_y = 7.0_f32;
        let pill_w = metrics.widthIncludingTrailingWhitespace + pad_x * 2.0;
        let pill_h = metrics.height + pad_y * 2.0;

        let bg = self.brush(Rgba::new(0.06, 0.08, 0.12, 0.88))?;
        let border = self.brush(accent)?;
        let fg = self.brush(Rgba::new(1.0, 1.0, 1.0, 1.0))?;

        let rrect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: cx - pill_w * 0.5,
                top: cy - pill_h * 0.5,
                right: cx + pill_w * 0.5,
                bottom: cy + pill_h * 0.5,
            },
            radiusX: pill_h * 0.5,
            radiusY: pill_h * 0.5,
        };

        self.rt.FillRoundedRectangle(&rrect, &bg);
        self.rt.DrawRoundedRectangle(&rrect, &border, 1.5, None);

        let text_rect = D2D_RECT_F {
            left: cx - pill_w * 0.5,
            top: cy - metrics.height * 0.5,
            right: cx + pill_w * 0.5,
            bottom: cy + metrics.height * 0.5,
        };
        self.rt.DrawText(
            text_slice,
            &self.text_format,
            &text_rect,
            &fg,
            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
        Ok(())
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_overlay_thread(
    state: Arc<Mutex<Vec<Annotation>>>,
    tx: mpsc::Sender<Result<(isize, i32, i32)>>,
) -> Result<()> {
    unsafe {
        let hinstance = GetModuleHandleW(None).context("GetModuleHandleW failed")?;
        let class_name: PCWSTR = w!("KarmaSkydiveOverlay");

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let width = GetSystemMetrics(SM_CXSCREEN);
        let height = GetSystemMetrics(SM_CYSCREEN);

        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;

        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("KARMA Overlay"),
            WS_POPUP,
            0,
            0,
            width,
            height,
            None,
            None,
            hinstance,
            None,
        )
        .context("Failed to create overlay window")?;

        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );

        let renderer = Renderer::new(width, height)?;
        // Initial blank frame so window starts completely transparent.
        renderer.render(hwnd, &[])?;

        let _ = tx.send(Ok((hwnd.0 as isize, width, height)));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_KARMA_RENDER => {
                    let snapshot = state.lock().map(|g| g.clone()).unwrap_or_default();
                    let _ = renderer.render(hwnd, &snapshot);
                }
                WM_KARMA_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    Ok(())
}
