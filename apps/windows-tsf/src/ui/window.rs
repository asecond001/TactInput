//! High-DPI aware, per-pixel alpha-transparent, non-activating Win32 popup window
//! (`WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED`)
//! hosting Direct2D offscreen premultiplied BGRA rendering presented via `UpdateLayeredWindow`.
//!
//! Never steals keyboard focus from host applications (Notepad, Chrome, VS Code), renders crisp
//! rounded corners without black opaque edges, clamps cleanly to the active monitor work area
//! (`MonitorFromPoint`), and routes mouse clicks back to the TSF text service cleanly.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint, GetDC,
    GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, KillTimer, LoadCursorW,
    RegisterClassExW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
    ULW_ALPHA, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_PAINT, WM_TIMER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::ui::model::UiCommand;
use crate::ui::renderer::{
    D2DRenderer, LayoutMetrics, OffscreenFrame, PillRect, RenderError, BASE_DPI,
};

const POPUP_CLASS_NAME: &str = "TactInputDirect2DPopupClass";
const TIMER_ANIM_ID: usize = 1;
const ANIM_TICK_MS: u32 = 16;
const ENTRANCE_DURATION_SECS: f32 = 0.095;
const PILL_GLIDE_DURATION_SECS: f32 = 0.075;

fn ease_out_cubic(t: f32) -> f32 {
    let u = (1.0 - t.clamp(0.0, 1.0)).max(0.0);
    1.0 - u * u * u
}

fn ease_out_expo(t: f32) -> f32 {
    let tc = t.clamp(0.0, 1.0);
    if tc >= 1.0 {
        1.0
    } else {
        1.0 - 2.0_f32.powf(-10.0 * tc)
    }
}

/// Callback invoked when the user clicks candidate or clipboard item `index` inside the popup.
pub type ItemClickCallback = Arc<dyn Fn(usize) + Send + Sync>;

/// Pure geometric helper placing the popup near `caret_rect` while clamping strictly
/// inside the target monitor's work area (handling multi-monitor & negative coordinates).
pub fn clamp_popup_to_work_area(
    caret_rect: RECT,
    popup_width_px: i32,
    popup_height_px: i32,
    work_area: RECT,
    vertical_gap_px: i32,
) -> POINT {
    let mut x = caret_rect.left;
    let mut y = caret_rect.bottom + vertical_gap_px;

    // Flip above the caret if placing below would clip past the bottom edge.
    if y + popup_height_px > work_area.bottom {
        let above_y = caret_rect.top - popup_height_px - vertical_gap_px;
        if above_y >= work_area.top {
            y = above_y;
        } else {
            y = (work_area.bottom - popup_height_px).max(work_area.top);
        }
    }

    if x + popup_width_px > work_area.right {
        x = work_area.right - popup_width_px;
    }
    if x < work_area.left {
        x = work_area.left;
    }
    if y < work_area.top {
        y = work_area.top;
    }

    POINT { x, y }
}

/// Query the monitor work area nearest `anchor` via `MonitorFromPoint` + `GetMonitorInfoW`.
pub fn monitor_work_area_for_point(anchor: POINT) -> RECT {
    // SAFETY: Standard read-only Win32 monitor query.
    unsafe {
        let hmon = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return info.rcWork;
        }
    }
    RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    }
}

struct WindowInner {
    renderer: D2DRenderer,
    current_ui: UiCommand,
    last_layout: Option<LayoutMetrics>,
    last_pos: Option<POINT>,
    dpi: f32,
    on_click: Option<ItemClickCallback>,
    visible: bool,
    entrance_start: Option<Instant>,
    pill_anim: Option<(PillRect, PillRect, Instant)>,
}

impl WindowInner {
    fn sample_animations(&mut self, now: Instant) -> (u8, i32, Option<PillRect>, bool) {
        let mut active = false;
        let mut alpha: u8 = 255;
        let mut y_offset_px: i32 = 0;

        if let Some(start) = self.entrance_start {
            let t = now.duration_since(start).as_secs_f32() / ENTRANCE_DURATION_SECS;
            if t >= 1.0 {
                self.entrance_start = None;
            } else {
                let p = ease_out_cubic(t);
                alpha = (72.0 + 183.0 * p).round().clamp(72.0, 255.0) as u8;
                y_offset_px = ((4.0 * self.dpi / BASE_DPI) * (1.0 - p)).round() as i32;
                active = true;
            }
        }

        let mut pill_override = None;
        if let Some((from, to, start)) = self.pill_anim {
            let t = now.duration_since(start).as_secs_f32() / PILL_GLIDE_DURATION_SECS;
            if t >= 1.0 {
                self.pill_anim = None;
            } else {
                pill_override = Some(from.lerp(to, ease_out_expo(t)));
                active = true;
            }
        }

        (alpha, y_offset_px, pill_override, active)
    }
}

/// Non-activating Direct2D layered popup window owned by the TSF thread.
pub struct TactPopupWindow {
    hwnd: HWND,
    state: Box<RefCell<WindowInner>>,
}

impl TactPopupWindow {
    /// Create a hidden non-activating layered popup window ready to display candidates or clipboard history.
    pub fn create(on_click: Option<ItemClickCallback>) -> Result<Self, RenderError> {
        ensure_window_class_registered()?;
        let renderer = D2DRenderer::new()?;
        let class_w: Vec<u16> = POPUP_CLASS_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let title_w: Vec<u16> = "TactInput Popup"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let state = Box::new(RefCell::new(WindowInner {
            renderer,
            current_ui: UiCommand::Hide,
            last_layout: None,
            last_pos: None,
            dpi: BASE_DPI,
            on_click,
            visible: false,
            entrance_start: None,
            pill_anim: None,
        }));

        // SAFETY: Creating a top-level non-activating layered popup window on the current thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )?
        };

        // Store raw pointer to boxed state in GWLP_USERDATA (kept alive for lifetime of `Self`).
        let state_ptr = (&*state as *const RefCell<WindowInner>) as isize;
        // SAFETY: `hwnd` is owned exclusively by `Self`; `Drop` clears `GWLP_USERDATA` and destroys `hwnd`
        // BEFORE `state` is dropped.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr);
            let dpi = GetDpiForWindow(hwnd);
            if dpi >= 48 {
                state.borrow_mut().dpi = dpi as f32;
            }
        }

        Ok(Self { hwnd, state })
    }

    /// Underlying Win32 `HWND` handle.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Current DPI reported for this popup window.
    pub fn dpi(&self) -> f32 {
        self.state.borrow().dpi
    }

    /// Update the popup content, render per-pixel alpha BGRA bitmap, and present near `caret_rect`
    /// without stealing focus or showing opaque black corner artifacts.
    pub fn apply_ui_command(
        &self,
        cmd: &UiCommand,
        caret_rect: RECT,
    ) -> Result<Option<LayoutMetrics>, RenderError> {
        match cmd {
            UiCommand::Hide => {
                self.hide();
                Ok(None)
            }
            UiCommand::ShowCandidates(vm) => {
                let (frame, pos, metrics, alpha, y_offset_px, anim_active) = {
                    let mut inner = self.state.borrow_mut();
                    let dpi = query_hwnd_dpi(self.hwnd, inner.dpi);
                    inner.dpi = dpi;
                    let prev_pill = inner.last_layout.as_ref().and_then(|l| l.selected_pill);
                    let same_kind = matches!(inner.current_ui, UiCommand::ShowCandidates(_));
                    let same_count = inner
                        .last_layout
                        .as_ref()
                        .is_some_and(|l| l.item_rects.len() == vm.candidates.len());

                    let target_frame = inner.renderer.render_candidate_offscreen(vm, dpi)?;
                    let now = Instant::now();
                    if !inner.visible {
                        inner.visible = true;
                        inner.entrance_start = Some(now);
                        inner.pill_anim = None;
                    } else if same_kind && same_count {
                        if let (Some(from_p), Some(to_p)) =
                            (prev_pill, target_frame.layout.selected_pill)
                        {
                            if from_p != to_p {
                                inner.pill_anim = Some((from_p, to_p, now));
                            }
                        }
                    } else {
                        inner.pill_anim = None;
                    }

                    let (alpha, y_offset_px, pill_override, anim_active) =
                        inner.sample_animations(now);
                    let frame = if pill_override.is_some() {
                        inner.renderer.render_candidate_offscreen_with_pill(
                            vm,
                            dpi,
                            pill_override,
                        )?
                    } else {
                        target_frame
                    };
                    let pos = compute_popup_pos(&caret_rect, frame.width, frame.height, dpi);
                    let metrics = frame.layout.clone();
                    inner.current_ui = cmd.clone();
                    inner.last_layout = Some(metrics.clone());
                    inner.last_pos = Some(pos);
                    (frame, pos, metrics, alpha, y_offset_px, anim_active)
                };

                let draw_pos = POINT {
                    x: pos.x,
                    y: pos.y + y_offset_px,
                };
                self.present_and_show(draw_pos, &frame, alpha)?;
                self.sync_anim_timer(anim_active);
                Ok(Some(metrics))
            }
            UiCommand::ShowClipboard(vm) => {
                let (frame, pos, metrics, alpha, y_offset_px, anim_active) = {
                    let mut inner = self.state.borrow_mut();
                    let dpi = query_hwnd_dpi(self.hwnd, inner.dpi);
                    inner.dpi = dpi;
                    let prev_pill = inner.last_layout.as_ref().and_then(|l| l.selected_pill);
                    let same_kind = matches!(inner.current_ui, UiCommand::ShowClipboard(_));
                    let same_count = inner
                        .last_layout
                        .as_ref()
                        .is_some_and(|l| l.item_rects.len() == vm.entries.len());

                    let target_frame = inner.renderer.render_clipboard_offscreen(vm, dpi)?;
                    let now = Instant::now();
                    if !inner.visible {
                        inner.visible = true;
                        inner.entrance_start = Some(now);
                        inner.pill_anim = None;
                    } else if same_kind && same_count {
                        if let (Some(from_p), Some(to_p)) =
                            (prev_pill, target_frame.layout.selected_pill)
                        {
                            if from_p != to_p {
                                inner.pill_anim = Some((from_p, to_p, now));
                            }
                        }
                    } else {
                        inner.pill_anim = None;
                    }

                    let (alpha, y_offset_px, pill_override, anim_active) =
                        inner.sample_animations(now);
                    let frame = if pill_override.is_some() {
                        inner.renderer.render_clipboard_offscreen_with_pill(
                            vm,
                            dpi,
                            pill_override,
                        )?
                    } else {
                        target_frame
                    };
                    let pos = compute_popup_pos(&caret_rect, frame.width, frame.height, dpi);
                    let metrics = frame.layout.clone();
                    inner.current_ui = cmd.clone();
                    inner.last_layout = Some(metrics.clone());
                    inner.last_pos = Some(pos);
                    (frame, pos, metrics, alpha, y_offset_px, anim_active)
                };

                let draw_pos = POINT {
                    x: pos.x,
                    y: pos.y + y_offset_px,
                };
                self.present_and_show(draw_pos, &frame, alpha)?;
                self.sync_anim_timer(anim_active);
                Ok(Some(metrics))
            }
        }
    }

    /// Hide the popup window immediately without altering foreground focus.
    pub fn hide(&self) {
        {
            let mut inner = self.state.borrow_mut();
            inner.current_ui = UiCommand::Hide;
            inner.last_layout = None;
            inner.last_pos = None;
            inner.visible = false;
            inner.entrance_start = None;
            inner.pill_anim = None;
        }
        // SAFETY: `self.hwnd` is valid for the lifetime of `Self`.
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_ANIM_ID);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Re-render the active UI command into the layered surface at its last known screen coordinate.
    pub fn paint_now(&self) -> Result<(), RenderError> {
        let mut inner = self.state.borrow_mut();
        let dpi = query_hwnd_dpi(self.hwnd, inner.dpi);
        inner.dpi = dpi;
        let frame = match &inner.current_ui {
            UiCommand::Hide => return Ok(()),
            UiCommand::ShowCandidates(vm) => inner.renderer.render_candidate_offscreen(vm, dpi)?,
            UiCommand::ShowClipboard(vm) => inner.renderer.render_clipboard_offscreen(vm, dpi)?,
        };
        inner.last_layout = Some(frame.layout.clone());
        let pos = inner.last_pos.unwrap_or(POINT { x: 160, y: 188 });
        drop(inner);
        self.present_and_show(pos, &frame, 255)
    }

    fn sync_anim_timer(&self, active: bool) {
        // SAFETY: `self.hwnd` is valid on this STA thread.
        unsafe {
            if active {
                let _ = SetTimer(self.hwnd, TIMER_ANIM_ID, ANIM_TICK_MS, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_ANIM_ID);
            }
        }
    }

    fn present_and_show(
        &self,
        pos: POINT,
        frame: &OffscreenFrame,
        alpha: u8,
    ) -> Result<(), RenderError> {
        present_layered_frame(self.hwnd, pos, frame, alpha)?;
        // SAFETY: `SWP_NOACTIVATE` + `SW_SHOWNOACTIVATE` preserve host foreground focus while keeping topmost Z-order.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }
}

impl Drop for TactPopupWindow {
    fn drop(&mut self) {
        // Detach userdata pointer and destroy window BEFORE `self.state` is freed.
        // SAFETY: `self.hwnd` is exclusively owned by `Self`.
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_ANIM_ID);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn ensure_window_class_registered() -> Result<(), RenderError> {
    static REGISTERED: OnceLock<Result<(), i32>> = OnceLock::new();
    let res = REGISTERED.get_or_init(|| {
        let class_w: Vec<u16> = POPUP_CLASS_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: Standard one-time Win32 window class registration.
        unsafe {
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(popup_wnd_proc),
                hCursor: cursor,
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            let atom = RegisterClassExW(&wc);
            if atom == 0 {
                // Class may already exist from a prior load in the same process; treat as OK.
                let err = windows::Win32::Foundation::GetLastError();
                if err != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS {
                    return Err(err.0 as i32);
                }
            }
            Ok(())
        }
    });
    match res {
        Ok(()) => Ok(()),
        Err(code) => Err(RenderError::Win32(windows::core::Error::from(
            windows::core::HRESULT(*code),
        ))),
    }
}

fn query_hwnd_dpi(hwnd: HWND, fallback: f32) -> f32 {
    // SAFETY: `hwnd` is valid on this thread.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi >= 48 {
        dpi as f32
    } else {
        fallback
    }
}

fn compute_popup_pos(caret_rect: &RECT, width_px: u32, height_px: u32, dpi: f32) -> POINT {
    let anchor = POINT {
        x: caret_rect.left,
        y: caret_rect.bottom,
    };
    let work_area = monitor_work_area_for_point(anchor);
    let gap = ((4.0 * dpi / BASE_DPI).round() as i32).max(2);
    clamp_popup_to_work_area(
        *caret_rect,
        width_px as i32,
        height_px as i32,
        work_area,
        gap,
    )
}

struct LayeredDcGuard {
    screen_dc: HDC,
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
}

impl Drop for LayeredDcGuard {
    fn drop(&mut self) {
        // SAFETY: Releases GDI bitmap/DC resources created by `present_layered_frame`.
        unsafe {
            if !self.mem_dc.0.is_null() {
                if !self.old_obj.0.is_null() {
                    let _ = SelectObject(self.mem_dc, self.old_obj);
                }
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.hbmp.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            }
            if !self.screen_dc.0.is_null() {
                let _ = ReleaseDC(None, self.screen_dc);
            }
        }
    }
}

fn present_layered_frame(
    hwnd: HWND,
    pos: POINT,
    frame: &OffscreenFrame,
    source_alpha: u8,
) -> Result<(), RenderError> {
    if frame.width == 0 || frame.height == 0 {
        return Err(RenderError::InvalidDimensions {
            width: frame.width,
            height: frame.height,
        });
    }
    let expected_len = (frame.width as usize) * (frame.height as usize) * 4;
    if frame.bgra_pixels.len() < expected_len {
        return Err(RenderError::InvalidDimensions {
            width: frame.width,
            height: frame.height,
        });
    }

    // SAFETY: Creating a temporary top-down 32bpp premultiplied BGRA DIB section and uploading via `UpdateLayeredWindow`.
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return Err(RenderError::Win32(windows::core::Error::from_win32()));
        }
        let mut guard = LayeredDcGuard {
            screen_dc,
            mem_dc: HDC::default(),
            hbmp: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
        };

        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.0.is_null() {
            return Err(RenderError::Win32(windows::core::Error::from_win32()));
        }
        guard.mem_dc = mem_dc;

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: frame.width as i32,
                // Negative height = top-down DIB matching Direct2D/WIC scanline order.
                biHeight: -(frame.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        guard.hbmp = hbmp;
        if bits.is_null() {
            return Err(RenderError::InvalidDimensions {
                width: frame.width,
                height: frame.height,
            });
        }

        std::ptr::copy_nonoverlapping(frame.bgra_pixels.as_ptr(), bits as *mut u8, expected_len);
        guard.old_obj = SelectObject(mem_dc, HGDIOBJ(hbmp.0));

        let pt_dst = pos;
        let size = SIZE {
            cx: frame.width as i32,
            cy: frame.height as i32,
        };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: source_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&pt_dst),
            Some(&size),
            mem_dc,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )?;
    }

    Ok(())
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowInner>;
            if !ptr.is_null() && new_dpi >= 48.0 {
                if let Ok(mut inner) = (*ptr).try_borrow_mut() {
                    inner.dpi = new_dpi;
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_ANIM_ID {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowInner>;
                if !ptr.is_null() {
                    let tick_render = (*ptr).try_borrow_mut().ok().and_then(|mut inner| {
                        if !inner.visible || matches!(inner.current_ui, UiCommand::Hide) {
                            return Some(Err(RenderError::InvalidDimensions {
                                width: 0,
                                height: 0,
                            }));
                        }
                        let now = Instant::now();
                        let (alpha, y_offset_px, pill_override, active) =
                            inner.sample_animations(now);
                        let dpi = inner.dpi;
                        let pos = inner.last_pos.unwrap_or(POINT { x: 160, y: 188 });
                        let frame_res = match &inner.current_ui {
                            UiCommand::Hide => return None,
                            UiCommand::ShowCandidates(vm) => inner
                                .renderer
                                .render_candidate_offscreen_with_pill(vm, dpi, pill_override),
                            UiCommand::ShowClipboard(vm) => inner
                                .renderer
                                .render_clipboard_offscreen_with_pill(vm, dpi, pill_override),
                        };
                        Some(frame_res.map(|frame| (frame, pos, alpha, y_offset_px, active)))
                    });
                    match tick_render {
                        Some(Ok((frame, pos, alpha, y_offset_px, active))) => {
                            let draw_pos = POINT {
                                x: pos.x,
                                y: pos.y + y_offset_px,
                            };
                            let _ = present_layered_frame(hwnd, draw_pos, &frame, alpha);
                            if !active {
                                let _ = KillTimer(hwnd, TIMER_ANIM_ID);
                            }
                        }
                        _ => {
                            let _ = KillTimer(hwnd, TIMER_ANIM_ID);
                        }
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowInner>;
            if !ptr.is_null() {
                let hit_and_cb = (*ptr).try_borrow().ok().and_then(|inner| {
                    let idx = inner.last_layout.as_ref()?.hit_test_pixel(x, y)?;
                    let cb = inner.on_click.clone()?;
                    Some((idx, cb))
                });
                if let Some((idx, cb)) = hit_and_cb {
                    cb(idx);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_popup_across_primary_and_negative_secondary_monitors() {
        let primary = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        // Normal placement below caret
        let p = clamp_popup_to_work_area(
            RECT {
                left: 100,
                top: 200,
                right: 102,
                bottom: 224,
            },
            300,
            80,
            primary,
            4,
        );
        assert_eq!(p.x, 100);
        assert_eq!(p.y, 228);

        // Near bottom-right corner -> flips above caret and clamps right edge
        let p_corner = clamp_popup_to_work_area(
            RECT {
                left: 1850,
                top: 1000,
                right: 1852,
                bottom: 1024,
            },
            300,
            80,
            primary,
            4,
        );
        assert_eq!(p_corner.x, 1620);
        assert_eq!(p_corner.y, 916);

        // Secondary monitor to the left (negative X coordinates)
        let left_monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1040,
        };
        let p_left = clamp_popup_to_work_area(
            RECT {
                left: -100,
                top: 300,
                right: -98,
                bottom: 320,
            },
            320,
            90,
            left_monitor,
            4,
        );
        assert_eq!(p_left.x, -320);
        assert_eq!(p_left.y, 324);
    }
}
