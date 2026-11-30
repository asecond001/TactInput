//! High-DPI aware, non-activating Win32 popup window (`WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW`)
//! hosting Direct2D rendering for the Candidate Bar and E2EE Clipboard History Popup.
//!
//! Never steals keyboard focus from host applications (Notepad, Chrome, VS Code), clamps
//! cleanly to the active monitor work area (`MonitorFromPoint`), and routes mouse clicks
//! back to the TSF text service without activating the popup.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_PAINT, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use crate::ui::model::UiCommand;
use crate::ui::renderer::{
    hwnd_as_render_target, D2DRenderer, LayoutMetrics, RenderError, BASE_DPI,
};

const POPUP_CLASS_NAME: &str = "TactInputDirect2DPopupClass";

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
    hwnd_target: Option<ID2D1HwndRenderTarget>,
    current_ui: UiCommand,
    last_layout: Option<LayoutMetrics>,
    dpi: f32,
    on_click: Option<ItemClickCallback>,
}

/// Non-activating Direct2D popup window owned by the TSF thread.
pub struct TactPopupWindow {
    hwnd: HWND,
    state: Box<RefCell<WindowInner>>,
}

impl TactPopupWindow {
    /// Create a hidden non-activating popup window ready to display candidates or clipboard history.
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
            hwnd_target: None,
            current_ui: UiCommand::Hide,
            last_layout: None,
            dpi: BASE_DPI,
            on_click,
        }));

        // SAFETY: Creating a top-level non-activating popup window on the current thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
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

    /// Update the popup content, reposition cleanly next to `caret_rect`, and repaint without stealing focus.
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
                let mut inner = self.state.borrow_mut();
                let dpi = query_hwnd_dpi(self.hwnd, inner.dpi);
                inner.dpi = dpi;
                let metrics = inner.renderer.measure_candidate(vm, dpi)?;
                inner.current_ui = cmd.clone();
                inner.last_layout = Some(metrics.clone());
                drop(inner);

                self.show_and_position(caret_rect, metrics.pixel_width, metrics.pixel_height);
                self.paint_now()?;
                Ok(Some(metrics))
            }
            UiCommand::ShowClipboard(vm) => {
                let mut inner = self.state.borrow_mut();
                let dpi = query_hwnd_dpi(self.hwnd, inner.dpi);
                inner.dpi = dpi;
                let metrics = inner.renderer.measure_clipboard(vm, dpi)?;
                inner.current_ui = cmd.clone();
                inner.last_layout = Some(metrics.clone());
                drop(inner);

                self.show_and_position(caret_rect, metrics.pixel_width, metrics.pixel_height);
                self.paint_now()?;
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
        }
        // SAFETY: `self.hwnd` is valid for the lifetime of `Self`.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// Trigger an immediate Direct2D repaint onto the HWND render target.
    pub fn paint_now(&self) -> Result<(), RenderError> {
        let mut inner = self.state.borrow_mut();
        paint_inner(self.hwnd, &mut inner)
    }

    fn show_and_position(&self, caret_rect: RECT, width_px: u32, height_px: u32) {
        let anchor = POINT {
            x: caret_rect.left,
            y: caret_rect.bottom,
        };
        let work_area = monitor_work_area_for_point(anchor);
        let gap = ((4.0 * self.dpi() / BASE_DPI).round() as i32).max(2);
        let pos = clamp_popup_to_work_area(
            caret_rect,
            width_px as i32,
            height_px as i32,
            work_area,
            gap,
        );

        // SAFETY: `SWP_NOACTIVATE` + `SW_SHOWNOACTIVATE` guarantee zero foreground focus stealing.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                pos.x,
                pos.y,
                width_px as i32,
                height_px as i32,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }
}

impl Drop for TactPopupWindow {
    fn drop(&mut self) {
        // Detach userdata pointer and destroy window BEFORE `self.state` is freed.
        // SAFETY: `self.hwnd` is exclusively owned by `Self`.
        unsafe {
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

fn paint_inner(hwnd: HWND, inner: &mut WindowInner) -> Result<(), RenderError> {
    let (w, h, dpi) = match &inner.last_layout {
        Some(m) => (m.pixel_width.max(1), m.pixel_height.max(1), inner.dpi),
        None => return Ok(()),
    };

    if inner.hwnd_target.is_none() {
        inner.hwnd_target = Some(inner.renderer.create_hwnd_target(hwnd, w, h, dpi)?);
    }

    if let Some(hwnd_rt) = inner.hwnd_target.as_ref() {
        // SAFETY: Resize and set DPI on live HWND render target before painting.
        unsafe {
            hwnd_rt.SetDpi(dpi, dpi);
            let _ = hwnd_rt.Resize(&D2D_SIZE_U {
                width: w,
                height: h,
            });
        }
        let target = hwnd_as_render_target(hwnd_rt)?;
        let draw_res = match &inner.current_ui {
            UiCommand::ShowCandidates(vm) => {
                inner.renderer.draw_candidate_to_target(&target, vm, dpi)
            }
            UiCommand::ShowClipboard(vm) => {
                inner.renderer.draw_clipboard_to_target(&target, vm, dpi)
            }
            UiCommand::Hide => return Ok(()),
        };
        if draw_res.is_err() {
            // Recreate target on device-lost errors cleanly.
            inner.hwnd_target = None;
        }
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
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowInner>;
            if !ptr.is_null() {
                if let Ok(mut inner) = (*ptr).try_borrow_mut() {
                    let _ = paint_inner(hwnd, &mut inner);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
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
