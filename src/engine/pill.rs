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
    ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_BACK, VK_CONTROL, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, KillTimer, PostMessageW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, UpdateLayeredWindow, GWLP_USERDATA, HWND_TOPMOST, MSG, SM_CXSCREEN,
    SWP_NOSIZE, SW_SHOWNA, SET_WINDOW_POS_FLAGS, ULW_ALPHA, WM_APP, WM_CHAR, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

// Exact top-center Skydive-style bar dimensions
const PILL_W: i32 = 590;
const PILL_H: i32 = 54;
const TOP_MARGIN: i32 = 18;
const TIMER_WAVE: usize = 1;
const WM_KARMA_PILL_UPDATE: u32 = WM_APP + 10;
const WM_KARMA_PILL_CLOSE: u32 = WM_APP + 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PillState {
    Idle,
    Listening,
    TextReady,
    Acting,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PillEvent {
    ToggleVoice,
    ToggleText,
    SubmitText(String),
    Stop,
    Close,
}

#[derive(Clone, Copy)]
struct RectF {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectF {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
    fn to_d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }
}

const ICON_BADGE: RectF = RectF::new(12.0, 11.0, 32.0, 32.0);
const TEXT_BOX: RectF = RectF::new(124.0, 10.0, 250.0, 34.0);
const BTN_VOICE: RectF = RectF::new(382.0, 10.0, 74.0, 34.0);
const BTN_STOP: RectF = RectF::new(464.0, 10.0, 62.0, 34.0);
const BTN_TEXT: RectF = RectF::new(532.0, 10.0, 24.0, 34.0);
const BTN_CLOSE: RectF = RectF::new(556.0, 10.0, 24.0, 34.0);

fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn state_meta(state: PillState) -> (&'static str, D2D1_COLOR_F) {
    match state {
        PillState::Idle => ("Ready", color(0.18, 0.56, 1.0, 1.0)),
        PillState::Listening => ("Listening", color(0.18, 0.62, 1.0, 1.0)),
        PillState::TextReady => ("Type", color(0.42, 0.56, 1.0, 1.0)),
        PillState::Acting => ("Acting", color(0.16, 0.80, 0.46, 1.0)),
        PillState::Stopped => ("Stopped", color(0.95, 0.30, 0.34, 1.0)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    TextBox,
    Voice,
    Stop,
    ToggleText,
    Close,
}

struct PillContext {
    state: Arc<Mutex<PillState>>,
    hover: Option<HoverTarget>,
    input_focused: bool,
    input_text: String,
    wave_tick: u64,
    dragging: bool,
    drag_start_cursor: POINT,
    drag_start_win: POINT,
    events_tx: mpsc::Sender<PillEvent>,
    renderer: PillRenderer,
}

/// Thread-safe handle to the top-center Skydive-style floating control bar.
pub struct PillHandle {
    hwnd: isize,
    state: Arc<Mutex<PillState>>,
    events_rx: mpsc::Receiver<PillEvent>,
    thread: Option<JoinHandle<()>>,
}

impl PillHandle {
    pub fn spawn(initial: PillState) -> Result<Self> {
        let state = Arc::new(Mutex::new(initial));
        let state_bg = Arc::clone(&state);
        let (init_tx, init_rx) = mpsc::channel::<Result<isize>>();
        let (events_tx, events_rx) = mpsc::channel::<PillEvent>();

        let thread = thread::spawn(move || {
            if let Err(err) = run_pill_thread(state_bg, events_tx, init_tx.clone()) {
                let _ = init_tx.send(Err(err));
            }
        });

        let hwnd = init_rx
            .recv()
            .context("Pill thread exited before creating window")??;

        Ok(Self {
            hwnd,
            state,
            events_rx,
            thread: Some(thread),
        })
    }

    pub fn set_state(&self, new_state: PillState) -> Result<()> {
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| anyhow!("Pill state mutex poisoned"))?;
            *guard = new_state;
        }
        unsafe {
            let _ = PostMessageW(
                HWND(self.hwnd as *mut _),
                WM_KARMA_PILL_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        Ok(())
    }

    pub fn try_recv_event(&self) -> Option<PillEvent> {
        self.events_rx.try_recv().ok()
    }

    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd as *mut _),
                    WM_KARMA_PILL_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            self.hwnd = 0;
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PillHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Surface {
    hdc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
}

impl Surface {
    unsafe fn new(width: i32, height: i32) -> Result<Self> {
        let hdc = CreateCompatibleDC(None);
        if hdc.0.is_null() {
            return Err(anyhow!("CreateCompatibleDC failed"));
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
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
        })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.hdc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.hdc);
        }
    }
}

struct PillRenderer {
    _d2d: ID2D1Factory,
    _dwrite: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    title_fmt: IDWriteTextFormat,
    sub_fmt: IDWriteTextFormat,
    input_fmt: IDWriteTextFormat,
    btn_fmt: IDWriteTextFormat,
    surface: Surface,
}

impl PillRenderer {
    unsafe fn new() -> Result<Self> {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

        let title_fmt = dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            13.5,
            w!("en-us"),
        )?;
        let _ = title_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let _ = title_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

        let sub_fmt = dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            10.5,
            w!("en-us"),
        )?;
        let _ = sub_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let _ = sub_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

        let input_fmt = dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_MEDIUM,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            12.5,
            w!("en-us"),
        )?;
        let _ = input_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let _ = input_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

        let btn_fmt = dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            12.0,
            w!("en-us"),
        )?;
        let _ = btn_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = btn_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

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
        let rt = d2d.CreateDCRenderTarget(&props)?;
        let surface = Surface::new(PILL_W, PILL_H)?;

        Ok(Self {
            _d2d: d2d,
            _dwrite: dwrite,
            rt,
            title_fmt,
            sub_fmt,
            input_fmt,
            btn_fmt,
            surface,
        })
    }

    unsafe fn brush(&self, c: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
        let base: ID2D1RenderTarget = self.rt.cast()?;
        Ok(base.CreateSolidColorBrush(&c, None)?)
    }

    unsafe fn draw_skydive_blue_icon(&self, accent: D2D1_COLOR_F) -> Result<()> {
        let cx = ICON_BADGE.x + ICON_BADGE.w * 0.5;
        let cy = ICON_BADGE.y + ICON_BADGE.h * 0.5;

        // Original copyright-safe KARMA badge: sleek rounded diamond-orb with geometric "K"
        let badge = D2D1_ROUNDED_RECT {
            rect: ICON_BADGE.to_d2d(),
            radiusX: 11.0,
            radiusY: 11.0,
        };
        let fill_color = if accent.r > 0.8 {
            accent
        } else {
            color(0.14, 0.45, 0.98, 1.0)
        };
        let bg = self.brush(fill_color)?;
        let border = self.brush(color(0.70, 0.88, 1.0, 0.55))?;
        self.rt.FillRoundedRectangle(&badge, &bg);
        self.rt.DrawRoundedRectangle(&badge, &border, 1.2, None);

        // Crisp geometric white "K" emblem
        let fg = self.brush(color(1.0, 1.0, 1.0, 0.98))?;
        self.rt.DrawLine(
            D2D_POINT_2F { x: cx - 5.5, y: cy - 7.5 },
            D2D_POINT_2F { x: cx - 5.5, y: cy + 7.5 },
            &fg,
            2.6,
            None,
        );
        self.rt.DrawLine(
            D2D_POINT_2F { x: cx + 5.5, y: cy - 7.5 },
            D2D_POINT_2F { x: cx - 3.8, y: cy },
            &fg,
            2.5,
            None,
        );
        self.rt.DrawLine(
            D2D_POINT_2F { x: cx - 3.8, y: cy },
            D2D_POINT_2F { x: cx + 5.8, y: cy + 7.5 },
            &fg,
            2.5,
            None,
        );
        Ok(())
    }

    unsafe fn draw_waveform(&self, rect: RectF, tick: u64, active: bool) -> Result<()> {
        let fg = self.brush(color(1.0, 1.0, 1.0, 1.0))?;
        let bars = 5usize;
        let spacing = 7.0_f32;
        let start_x = rect.x + rect.w * 0.5 - ((bars - 1) as f32 * spacing) * 0.5;
        let cy = rect.y + rect.h * 0.5;

        for i in 0..bars {
            let phase = (tick as f32 * 0.35) + (i as f32 * 1.1);
            let h = if active {
                6.0 + (phase.sin().abs() * 14.0)
            } else {
                6.0
            };
            let x = start_x + i as f32 * spacing;
            self.rt.DrawLine(
                D2D_POINT_2F { x, y: cy - h * 0.5 },
                D2D_POINT_2F { x, y: cy + h * 0.5 },
                &fg,
                3.0,
                None,
            );
        }
        Ok(())
    }

    unsafe fn render(&self, hwnd: HWND, ctx: &PillContext) -> Result<()> {
        let state = ctx.state.lock().map(|g| *g).unwrap_or(PillState::Idle);
        let (status_text, accent) = state_meta(state);

        let bind_rect = RECT {
            left: 0,
            top: 0,
            right: PILL_W,
            bottom: PILL_H,
        };
        self.rt.BindDC(self.surface.hdc, &bind_rect)?;
        self.rt.BeginDraw();
        self.rt.Clear(Some(&color(0.0, 0.0, 0.0, 0.0)));

        // Outer floating top-center capsule
        let shell = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 1.5,
                top: 1.5,
                right: PILL_W as f32 - 1.5,
                bottom: PILL_H as f32 - 1.5,
            },
            radiusX: (PILL_H as f32 - 3.0) * 0.5,
            radiusY: (PILL_H as f32 - 3.0) * 0.5,
        };
        let shell_bg = self.brush(color(0.07, 0.08, 0.11, 0.95))?;
        let shell_border = self.brush(color(1.0, 1.0, 1.0, 0.18))?;
        self.rt.FillRoundedRectangle(&shell, &shell_bg);
        self.rt.DrawRoundedRectangle(&shell, &shell_border, 1.2, None);

        // Blue Skydive icon badge
        self.draw_skydive_blue_icon(accent)?;

        // Title + compact status
        let fg_white = self.brush(color(0.96, 0.97, 0.99, 1.0))?;
        let fg_sub = self.brush(accent)?;
        let title_w = HSTRING::from("KARMA");
        let sub_w = HSTRING::from(status_text);
        self.rt.DrawText(
            title_w.as_wide(),
            &self.title_fmt,
            &RectF::new(52.0, 9.0, 70.0, 19.0).to_d2d(),
            &fg_white,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        self.rt.DrawText(
            sub_w.as_wide(),
            &self.sub_fmt,
            &RectF::new(52.0, 27.0, 70.0, 17.0).to_d2d(),
            &fg_sub,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Inline Text Input Box
        let tb_rect = D2D1_ROUNDED_RECT {
            rect: TEXT_BOX.to_d2d(),
            radiusX: 17.0,
            radiusY: 17.0,
        };
        let tb_bg = self.brush(if ctx.input_focused {
            color(1.0, 1.0, 1.0, 0.13)
        } else if ctx.hover == Some(HoverTarget::TextBox) {
            color(1.0, 1.0, 1.0, 0.10)
        } else {
            color(1.0, 1.0, 1.0, 0.06)
        })?;
        let tb_border = self.brush(if ctx.input_focused {
            color(0.22, 0.58, 1.0, 0.95)
        } else {
            color(1.0, 1.0, 1.0, 0.14)
        })?;
        self.rt.FillRoundedRectangle(&tb_rect, &tb_bg);
        self.rt.DrawRoundedRectangle(&tb_rect, &tb_border, 1.2, None);

        let show_caret = ctx.input_focused && ((ctx.wave_tick / 5) % 2 == 0);
        let display = if ctx.input_text.is_empty() && !ctx.input_focused {
            "Type command... (Ctrl+D)".to_string()
        } else if show_caret {
            format!("{}|", ctx.input_text)
        } else {
            ctx.input_text.clone()
        };
        let text_brush = self.brush(if ctx.input_text.is_empty() && !ctx.input_focused {
            color(0.68, 0.72, 0.78, 0.78)
        } else {
            color(1.0, 1.0, 1.0, 0.96)
        })?;
        let disp_w = HSTRING::from(display);
        let inner = RectF::new(TEXT_BOX.x + 12.0, TEXT_BOX.y, TEXT_BOX.w - 22.0, TEXT_BOX.h);
        self.rt.DrawText(
            disp_w.as_wide(),
            &self.input_fmt,
            &inner.to_d2d(),
            &text_brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Voice / Live Waveform button
        let voice_active = state == PillState::Listening || state == PillState::Acting;
        let voice_rrect = D2D1_ROUNDED_RECT {
            rect: BTN_VOICE.to_d2d(),
            radiusX: 17.0,
            radiusY: 17.0,
        };
        let v_bg = self.brush(if voice_active {
            color(0.18, 0.56, 1.0, 0.96)
        } else if ctx.hover == Some(HoverTarget::Voice) {
            color(1.0, 1.0, 1.0, 0.16)
        } else {
            color(1.0, 1.0, 1.0, 0.08)
        })?;
        let v_border = self.brush(if voice_active {
            color(0.45, 0.75, 1.0, 1.0)
        } else {
            color(1.0, 1.0, 1.0, 0.14)
        })?;
        self.rt.FillRoundedRectangle(&voice_rrect, &v_bg);
        self.rt.DrawRoundedRectangle(&voice_rrect, &v_border, 1.2, None);

        if voice_active {
            self.draw_waveform(BTN_VOICE, ctx.wave_tick, true)?;
        } else {
            let vw = HSTRING::from("Voice");
            self.rt.DrawText(
                vw.as_wide(),
                &self.btn_fmt,
                &BTN_VOICE.to_d2d(),
                &fg_white,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }

        // Stop button (halts execution while keeping top bar open)
        let stop_rrect = D2D1_ROUNDED_RECT {
            rect: BTN_STOP.to_d2d(),
            radiusX: 17.0,
            radiusY: 17.0,
        };
        let s_bg = self.brush(if ctx.hover == Some(HoverTarget::Stop) {
            color(0.96, 0.28, 0.34, 0.98)
        } else {
            color(0.86, 0.22, 0.28, 0.86)
        })?;
        let s_border = self.brush(color(1.0, 0.50, 0.54, 0.9))?;
        self.rt.FillRoundedRectangle(&stop_rrect, &s_bg);
        self.rt.DrawRoundedRectangle(&stop_rrect, &s_border, 1.2, None);
        let sw = HSTRING::from("Stop");
        self.rt.DrawText(
            sw.as_wide(),
            &self.btn_fmt,
            &BTN_STOP.to_d2d(),
            &fg_white,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Quick Text toggle glyph (Ctrl+D)
        let t_fg = self.brush(if ctx.hover == Some(HoverTarget::ToggleText) {
            color(1.0, 1.0, 1.0, 0.95)
        } else {
            color(0.70, 0.74, 0.80, 0.75)
        })?;
        let tw = HSTRING::from("⌨");
        self.rt.DrawText(
            tw.as_wide(),
            &self.btn_fmt,
            &BTN_TEXT.to_d2d(),
            &t_fg,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        // Close (×) button
        let c_fg = self.brush(if ctx.hover == Some(HoverTarget::Close) {
            color(1.0, 1.0, 1.0, 0.95)
        } else {
            color(0.70, 0.74, 0.80, 0.75)
        })?;
        let cw = HSTRING::from("×");
        self.rt.DrawText(
            cw.as_wide(),
            &self.btn_fmt,
            &BTN_CLOSE.to_d2d(),
            &c_fg,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        self.rt.EndDraw(None, None)?;

        let src_pt = POINT { x: 0, y: 0 };
        let size = SIZE {
            cx: PILL_W,
            cy: PILL_H,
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
            None,
            Some(&size),
            self.surface.hdc,
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )?;
        Ok(())
    }
}

fn hit_test(px: f32, py: f32) -> Option<HoverTarget> {
    if TEXT_BOX.contains(px, py) {
        Some(HoverTarget::TextBox)
    } else if BTN_VOICE.contains(px, py) {
        Some(HoverTarget::Voice)
    } else if BTN_STOP.contains(px, py) {
        Some(HoverTarget::Stop)
    } else if BTN_TEXT.contains(px, py) {
        Some(HoverTarget::ToggleText)
    } else if BTN_CLOSE.contains(px, py) {
        Some(HoverTarget::Close)
    } else {
        None
    }
}

unsafe fn redraw(hwnd: HWND, ctx: &PillContext) {
    let _ = ctx.renderer.render(hwnd, ctx);
}

unsafe extern "system" fn pill_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PillContext;
    if ptr.is_null() {
        return match msg {
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        };
    }

    let ctx = &mut *ptr;
    match msg {
        WM_KARMA_PILL_UPDATE => {
            redraw(hwnd, ctx);
            LRESULT(0)
        }
        WM_KARMA_PILL_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_WAVE {
                let st = ctx.state.lock().map(|g| *g).unwrap_or(PillState::Idle);
                if st == PillState::Listening || st == PillState::Acting || ctx.input_focused {
                    ctx.wave_tick = ctx.wave_tick.wrapping_add(1);
                    redraw(hwnd, ctx);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl_down = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if ctrl_down && (vk == b'D' as u16 || vk == b'd' as u16) {
                let _ = ctx.events_tx.send(PillEvent::ToggleVoice);
                redraw(hwnd, ctx);
                return LRESULT(0);
            }
            if ctx.input_focused {
                if vk == VK_BACK.0 {
                    ctx.input_text.pop();
                    redraw(hwnd, ctx);
                } else if vk == VK_RETURN.0 {
                    let cmd = ctx.input_text.trim().to_string();
                    ctx.input_text.clear();
                    ctx.input_focused = false;
                    if !cmd.is_empty() {
                        let _ = ctx.events_tx.send(PillEvent::SubmitText(cmd));
                    }
                    redraw(hwnd, ctx);
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if ctx.input_focused {
                if let Some(ch) = char::from_u32(wparam.0 as u32) {
                    if !ch.is_control() && ctx.input_text.len() < 200 {
                        ctx.input_text.push(ch);
                        redraw(hwnd, ctx);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let px = (lparam.0 & 0xFFFF) as i16 as f32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if ctx.dragging {
                let mut cur = POINT::default();
                let _ = GetCursorPos(&mut cur);
                let nx = ctx.drag_start_win.x + (cur.x - ctx.drag_start_cursor.x);
                let ny = ctx.drag_start_win.y + (cur.y - ctx.drag_start_cursor.y);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    nx,
                    ny,
                    0,
                    0,
                    SWP_NOSIZE,
                );
            } else {
                let new_hover = hit_test(px, py);
                if new_hover != ctx.hover {
                    ctx.hover = new_hover;
                    redraw(hwnd, ctx);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let px = (lparam.0 & 0xFFFF) as i16 as f32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            match hit_test(px, py) {
                Some(HoverTarget::TextBox) => {
                    ctx.input_focused = true;
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(hwnd);
                    let _ = ctx.events_tx.send(PillEvent::ToggleText);
                    redraw(hwnd, ctx);
                }
                Some(HoverTarget::Voice) => {
                    ctx.input_focused = false;
                    let _ = ctx.events_tx.send(PillEvent::ToggleVoice);
                    redraw(hwnd, ctx);
                }
                Some(HoverTarget::ToggleText) => {
                    ctx.input_focused = true;
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(hwnd);
                    let _ = ctx.events_tx.send(PillEvent::ToggleText);
                    redraw(hwnd, ctx);
                }
                Some(HoverTarget::Stop) => {
                    ctx.input_focused = false;
                    let _ = ctx.events_tx.send(PillEvent::Stop);
                    redraw(hwnd, ctx);
                }
                Some(HoverTarget::Close) => {
                    let _ = ctx.events_tx.send(PillEvent::Close);
                }
                None => {
                    ctx.input_focused = false;
                    ctx.dragging = true;
                    let mut cur = POINT::default();
                    let mut rect = RECT::default();
                    let _ = GetCursorPos(&mut cur);
                    let _ = GetWindowRect(hwnd, &mut rect);
                    ctx.drag_start_cursor = cur;
                    ctx.drag_start_win = POINT {
                        x: rect.left,
                        y: rect.top,
                    };
                    SetCapture(hwnd);
                    redraw(hwnd, ctx);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if ctx.dragging {
                ctx.dragging = false;
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_WAVE);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn run_pill_thread(
    state: Arc<Mutex<PillState>>,
    events_tx: mpsc::Sender<PillEvent>,
    init_tx: mpsc::Sender<Result<isize>>,
) -> Result<()> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name: PCWSTR = w!("KarmaSkydiveTopBar");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(pill_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        // Exact Skydive placement: TOP-CENTER of screen
        let x = (screen_w - PILL_W) / 2;
        let y = TOP_MARGIN;

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("KARMA Bar"),
            WS_POPUP,
            x,
            y,
            PILL_W,
            PILL_H,
            None,
            None,
            hinstance,
            None,
        )
        .context("Failed to create top-center bar window")?;

        let renderer = PillRenderer::new()?;
        let mut ctx = Box::new(PillContext {
            state,
            hover: None,
            input_focused: false,
            input_text: String::new(),
            wave_tick: 0,
            dragging: false,
            drag_start_cursor: POINT::default(),
            drag_start_win: POINT::default(),
            events_tx,
            renderer,
        });

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut *ctx as *mut PillContext as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, PILL_W, PILL_H, SET_WINDOW_POS_FLAGS(0));
        let _ = SetTimer(hwnd, TIMER_WAVE, 80, None);
        redraw(hwnd, &ctx);

        let _ = init_tx.send(Ok(hwnd.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(ctx);
    }
    Ok(())
}
