//! High-DPI Direct2D + DirectWrite + WIC renderer for TactInput's Candidate Window
//! and E2EE Clipboard History Floating Popup.
//!
//! Supports BOTH live `ID2D1HwndRenderTarget` rendering (for the Win32 `WS_EX_NOACTIVATE`
//! popup window) and deterministic offscreen WIC bitmap rendering at arbitrary DPIs
//! (`96`, `144`, `192` = 100%, 150%, 200%) with native WIC PNG export.

use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tact_core::ime::{CandidateOrientation, CandidateTheme, InputMode};
use tact_core::ipc::SyncConnectionState;
use thiserror::Error;
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_READING_DIRECTION_LEFT_TO_RIGHT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, CLSID_WICImagingFactory2, GUID_ContainerFormatPng,
    GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory, WICBitmapCacheOnLoad,
    WICBitmapEncoderNoCache, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};

use crate::ui::model::{CandidateViewModel, ClipboardViewModel};

/// Baseline Windows DPI (100% scaling).
pub const BASE_DPI: f32 = 96.0;

/// Compact transparent outer margin (in DIPs) reserved around floating cards for soft elevation shadow.
const SHADOW_MARGIN_X: f32 = 5.0;
const SHADOW_MARGIN_TOP: f32 = 3.0;
const SHADOW_MARGIN_BOTTOM: f32 = 7.0;

/// Logical DIP rectangle used for animated selection pill interpolation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PillRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl PillRect {
    /// Linearly interpolate between two pill rectangles.
    pub fn lerp(self, target: Self, t: f32) -> Self {
        let clamped = t.clamp(0.0, 1.0);
        Self {
            left: self.left + (target.left - self.left) * clamped,
            top: self.top + (target.top - self.top) * clamped,
            right: self.right + (target.right - self.right) * clamped,
            bottom: self.bottom + (target.bottom - self.bottom) * clamped,
        }
    }

    fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }
}

/// Errors raised during Direct2D / DirectWrite / WIC initialization or rendering.
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("Direct2D/DirectWrite/WIC Win32 error: {0}")]
    Win32(#[from] windows::core::Error),
    #[error("invalid DPI value: {0}")]
    InvalidDpi(f32),
    #[error("empty bitmap dimensions ({width}x{height})")]
    InvalidDimensions { width: u32, height: u32 },
}

/// Interactive hit-test rectangle (in logical DIPs) for mouse clicks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitRect {
    pub index: usize,
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl HitRect {
    /// Returns `true` if logical DIP coordinates `(x, y)` lie within this item rect.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    /// Returns `true` if two hit rects overlap with positive area.
    pub fn overlaps(&self, other: &HitRect) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }
}

/// DirectWrite measurement record verifying zero text clipping or truncation.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBoundsCheck {
    pub label: String,
    pub measured_left: f32,
    pub measured_top: f32,
    pub measured_width: f32,
    pub measured_height: f32,
    pub box_left: f32,
    pub box_top: f32,
    pub box_width: f32,
    pub box_height: f32,
}

impl TextBoundsCheck {
    /// Verifies that the measured DirectWrite glyph metrics fit cleanly inside the allocated box
    /// (including horizontal/vertical alignment offsets) and strictly within the outer card bounds.
    pub fn fits_without_clipping(&self, card_w: f32, card_h: f32) -> bool {
        let eps = 0.5_f32;
        let glyph_left = self.box_left + self.measured_left;
        let glyph_top = self.box_top + self.measured_top;
        let glyph_right = glyph_left + self.measured_width;
        let glyph_bottom = glyph_top + self.measured_height;

        self.measured_left >= -eps
            && self.measured_top >= -eps
            && self.measured_left + self.measured_width <= self.box_width + eps
            && self.measured_top + self.measured_height <= self.box_height + eps
            && glyph_left >= -eps
            && glyph_top >= -eps
            && glyph_right <= card_w + eps
            && glyph_bottom <= card_h + eps
    }
}

/// Computed layout metrics for either the Candidate Window or Clipboard Popup.
#[derive(Debug, Clone)]
pub struct LayoutMetrics {
    pub logical_width: f32,
    pub logical_height: f32,
    pub pixel_width: u32,
    pub pixel_height: u32,
    pub dpi: f32,
    pub item_rects: Vec<HitRect>,
    pub selected_pill: Option<PillRect>,
    pub text_bounds: Vec<TextBoundsCheck>,
}

impl LayoutMetrics {
    /// Hit-test a physical client pixel coordinate `(px, py)` against clickable items.
    pub fn hit_test_pixel(&self, px: f32, py: f32) -> Option<usize> {
        let scale = self.dpi / BASE_DPI;
        if scale <= 0.0 {
            return None;
        }
        let dip_x = px / scale;
        let dip_y = py / scale;
        self.item_rects
            .iter()
            .find(|r| r.contains(dip_x, dip_y))
            .map(|r| r.index)
    }

    /// Assert that all measured text items fit within their boxes and the card without clipping,
    /// and no two clickable item rectangles overlap.
    pub fn assert_clean_layout(&self) -> Result<(), String> {
        for check in &self.text_bounds {
            if !check.fits_without_clipping(self.logical_width, self.logical_height) {
                return Err(format!(
                    "text '{}' clipped: measured {:.2}x{:.2} in box ({:.2},{:.2} {:.2}x{:.2}) on card {:.2}x{:.2}",
                    check.label,
                    check.measured_width,
                    check.measured_height,
                    check.box_left,
                    check.box_top,
                    check.box_width,
                    check.box_height,
                    self.logical_width,
                    self.logical_height,
                ));
            }
        }
        for i in 0..self.item_rects.len() {
            let r = &self.item_rects[i];
            if r.left < 0.0
                || r.top < 0.0
                || r.right > self.logical_width + 0.5
                || r.bottom > self.logical_height + 0.5
            {
                return Err(format!(
                    "item rect {} ({:?}) overflows card {:.2}x{:.2}",
                    r.index, r, self.logical_width, self.logical_height
                ));
            }
            for other in &self.item_rects[i + 1..] {
                if r.overlaps(other) {
                    return Err(format!(
                        "item rects {} and {} overlap: {:?} vs {:?}",
                        r.index, other.index, r, other
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Rendered offscreen frame in premultiplied 32-bpp BGRA pixel format.
#[derive(Debug, Clone)]
pub struct OffscreenFrame {
    pub width: u32,
    pub height: u32,
    pub dpi: f32,
    pub bgra_pixels: Vec<u8>,
    pub layout: LayoutMetrics,
    pub render_duration: Duration,
}

impl OffscreenFrame {
    /// Count pixels whose alpha channel is non-zero.
    pub fn non_empty_pixel_count(&self) -> usize {
        self.bgra_pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count()
    }

    /// Count distinct quantized RGB color buckets (proving card, border, highlight, and glyphs rendered).
    pub fn distinct_color_count(&self) -> usize {
        let mut seen = std::collections::HashSet::new();
        for px in self.bgra_pixels.as_chunks::<4>().0 {
            if px[3] > 0 {
                // Quantize slightly to count distinct rendered color tones cleanly.
                let key = ((px[2] >> 3), (px[1] >> 3), (px[0] >> 3));
                seen.insert(key);
            }
        }
        seen.len()
    }
}

/// Color palette for TactInput's Interact® Warm Olive (Light) & Deep Olive Charcoal (Dark) card UI.
struct Palette {
    card_bg: D2D1_COLOR_F,
    card_border: D2D1_COLOR_F,
    card_rim_hi: D2D1_COLOR_F,
    divider: D2D1_COLOR_F,
    ink_primary: D2D1_COLOR_F,
    ink_secondary: D2D1_COLOR_F,
    ink_muted: D2D1_COLOR_F,
    accent_bg: D2D1_COLOR_F,
    accent_fg: D2D1_COLOR_F,
    sage_accent: D2D1_COLOR_F,
    selected_idx: D2D1_COLOR_F,
    badge_en_bg: D2D1_COLOR_F,
    badge_en_fg: D2D1_COLOR_F,
    badge_offline_bg: D2D1_COLOR_F,
    badge_online_bg: D2D1_COLOR_F,
    badge_status_fg: D2D1_COLOR_F,
    selected_bg: D2D1_COLOR_F,
    selected_border: D2D1_COLOR_F,
    tag_bg: D2D1_COLOR_F,
    shadow_inner: D2D1_COLOR_F,
}

impl Palette {
    fn light() -> Self {
        Self {
            card_bg: rgba(0xFF, 0xFE, 0xF9, 1.0),
            card_border: rgba(0xD9, 0xDC, 0xCF, 1.0),
            card_rim_hi: rgba(0xFF, 0xFF, 0xFF, 0.92),
            divider: rgba(0xE1, 0xE3, 0xD8, 1.0),
            ink_primary: rgba(0x24, 0x27, 0x1F, 1.0),
            ink_secondary: rgba(0x65, 0x68, 0x5D, 1.0),
            ink_muted: rgba(0x78, 0x7B, 0x6F, 1.0),
            accent_bg: rgba(0x24, 0x27, 0x1F, 1.0),
            accent_fg: rgba(0xD7, 0xF7, 0x9B, 1.0),
            sage_accent: rgba(0x77, 0x95, 0x47, 1.0),
            selected_idx: rgba(0x4F, 0x71, 0x39, 1.0),
            badge_en_bg: rgba(0x65, 0x68, 0x5D, 1.0),
            badge_en_fg: rgba(0xFF, 0xFE, 0xF9, 1.0),
            badge_offline_bg: rgba(0xB8, 0x5D, 0x3B, 1.0),
            badge_online_bg: rgba(0x4F, 0x71, 0x39, 1.0),
            badge_status_fg: rgba(0xFF, 0xFE, 0xF9, 1.0),
            selected_bg: rgba(0xEC, 0xFA, 0xD1, 1.0),
            selected_border: rgba(0xC2, 0xDE, 0x84, 1.0),
            tag_bg: rgba(0xED, 0xEC, 0xE5, 1.0),
            shadow_inner: rgba(0x1F, 0x2A, 0x18, 0.11),
        }
    }

    fn dark() -> Self {
        Self {
            card_bg: rgba(0x29, 0x2E, 0x23, 1.0),
            card_border: rgba(0x3A, 0x40, 0x32, 1.0),
            card_rim_hi: rgba(0xFF, 0xFF, 0xFF, 0.07),
            divider: rgba(0x35, 0x3B, 0x2E, 1.0),
            ink_primary: rgba(0xEF, 0xF1, 0xE6, 1.0),
            ink_secondary: rgba(0xC6, 0xCC, 0xB9, 1.0),
            ink_muted: rgba(0xA3, 0xAA, 0x98, 1.0),
            accent_bg: rgba(0x36, 0x41, 0x29, 1.0),
            accent_fg: rgba(0xD7, 0xF7, 0x9B, 1.0),
            sage_accent: rgba(0x9F, 0xC6, 0x5D, 1.0),
            selected_idx: rgba(0xD7, 0xF7, 0x9B, 1.0),
            badge_en_bg: rgba(0x3A, 0x40, 0x32, 1.0),
            badge_en_fg: rgba(0xEF, 0xF1, 0xE6, 1.0),
            badge_offline_bg: rgba(0xA3, 0x57, 0x37, 1.0),
            badge_online_bg: rgba(0x4F, 0x71, 0x39, 1.0),
            badge_status_fg: rgba(0xEF, 0xF1, 0xE6, 1.0),
            selected_bg: rgba(0x3A, 0x46, 0x2B, 1.0),
            selected_border: rgba(0xD7, 0xF7, 0x9B, 0.45),
            tag_bg: rgba(0x20, 0x23, 0x1C, 1.0),
            shadow_inner: rgba(0x00, 0x00, 0x00, 0.44),
        }
    }

    fn for_theme(theme: CandidateTheme) -> Self {
        if theme_is_dark(theme) {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

fn theme_is_dark(theme: CandidateTheme) -> bool {
    match theme {
        CandidateTheme::Light => false,
        CandidateTheme::Dark => true,
        CandidateTheme::System => cached_system_prefers_dark_theme(),
    }
}

fn cached_system_prefers_dark_theme() -> bool {
    static CACHE: OnceLock<Mutex<(bool, Instant)>> = OnceLock::new();
    let cell = CACHE.get_or_init(|| Mutex::new((system_prefers_dark_theme(), Instant::now())));
    if let Ok(mut guard) = cell.lock() {
        if guard.1.elapsed() >= Duration::from_secs(2) {
            guard.0 = system_prefers_dark_theme();
            guard.1 = Instant::now();
        }
        guard.0
    } else {
        system_prefers_dark_theme()
    }
}

fn system_prefers_dark_theme() -> bool {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_name: Vec<u16> = "AppsUseLightTheme"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut hkey = HKEY::default();
    // SAFETY: Read-only query against HKCU Personalize key with null-terminated UTF-16 strings.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut data: u32 = 1;
        let mut data_size = std::mem::size_of::<u32>() as u32;
        let mut reg_type = REG_DWORD;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut reg_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut data_size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && data == 0
    }
}

struct TargetBrushes {
    card_bg: ID2D1SolidColorBrush,
    card_border: ID2D1SolidColorBrush,
    card_rim_hi: ID2D1SolidColorBrush,
    divider: ID2D1SolidColorBrush,
    ink_primary: ID2D1SolidColorBrush,
    ink_secondary: ID2D1SolidColorBrush,
    ink_muted: ID2D1SolidColorBrush,
    accent_bg: ID2D1SolidColorBrush,
    accent_fg: ID2D1SolidColorBrush,
    sage_accent: ID2D1SolidColorBrush,
    selected_idx: ID2D1SolidColorBrush,
    badge_en_bg: ID2D1SolidColorBrush,
    badge_en_fg: ID2D1SolidColorBrush,
    badge_offline_bg: ID2D1SolidColorBrush,
    badge_online_bg: ID2D1SolidColorBrush,
    badge_status_fg: ID2D1SolidColorBrush,
    selected_bg: ID2D1SolidColorBrush,
    selected_border: ID2D1SolidColorBrush,
    tag_bg: ID2D1SolidColorBrush,
    shadow_inner: ID2D1SolidColorBrush,
}

impl TargetBrushes {
    fn create(target: &ID2D1RenderTarget, p: &Palette) -> Result<Self, RenderError> {
        // SAFETY: `target` is a valid live Direct2D render target; all color structs are valid.
        unsafe {
            Ok(Self {
                card_bg: target.CreateSolidColorBrush(&p.card_bg, None)?,
                card_border: target.CreateSolidColorBrush(&p.card_border, None)?,
                card_rim_hi: target.CreateSolidColorBrush(&p.card_rim_hi, None)?,
                divider: target.CreateSolidColorBrush(&p.divider, None)?,
                ink_primary: target.CreateSolidColorBrush(&p.ink_primary, None)?,
                ink_secondary: target.CreateSolidColorBrush(&p.ink_secondary, None)?,
                ink_muted: target.CreateSolidColorBrush(&p.ink_muted, None)?,
                accent_bg: target.CreateSolidColorBrush(&p.accent_bg, None)?,
                accent_fg: target.CreateSolidColorBrush(&p.accent_fg, None)?,
                sage_accent: target.CreateSolidColorBrush(&p.sage_accent, None)?,
                selected_idx: target.CreateSolidColorBrush(&p.selected_idx, None)?,
                badge_en_bg: target.CreateSolidColorBrush(&p.badge_en_bg, None)?,
                badge_en_fg: target.CreateSolidColorBrush(&p.badge_en_fg, None)?,
                badge_offline_bg: target.CreateSolidColorBrush(&p.badge_offline_bg, None)?,
                badge_online_bg: target.CreateSolidColorBrush(&p.badge_online_bg, None)?,
                badge_status_fg: target.CreateSolidColorBrush(&p.badge_status_fg, None)?,
                selected_bg: target.CreateSolidColorBrush(&p.selected_bg, None)?,
                selected_border: target.CreateSolidColorBrush(&p.selected_border, None)?,
                tag_bg: target.CreateSolidColorBrush(&p.tag_bg, None)?,
                shadow_inner: target.CreateSolidColorBrush(&p.shadow_inner, None)?,
            })
        }
    }
}

/// Reusable offscreen WIC render surface for high-frequency frame updates (eliminates per-frame
/// WIC bitmap & brush recreation overhead across Light, Dark, and System themes).
pub struct OffscreenSurface {
    bitmap: IWICBitmap,
    target: ID2D1RenderTarget,
    brushes_light: TargetBrushes,
    brushes_dark: TargetBrushes,
    width: u32,
    height: u32,
    dpi: f32,
}

impl OffscreenSurface {
    fn brushes_for_theme(&self, theme: CandidateTheme) -> &TargetBrushes {
        if theme_is_dark(theme) {
            &self.brushes_dark
        } else {
            &self.brushes_light
        }
    }
}

/// Direct2D + DirectWrite + WIC renderer shared by live HWND popups and offscreen snapshot tests.
pub struct D2DRenderer {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    wic_factory: IWICImagingFactory,
    fmt_preedit: IDWriteTextFormat,
    fmt_candidate: IDWriteTextFormat,
    fmt_index: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
}

impl D2DRenderer {
    /// Initialize Direct2D, DirectWrite, and WIC factories along with cached font formats.
    pub fn new() -> Result<Self, RenderError> {
        // Ensure COM is initialized on the calling thread for WIC factory creation.
        // Ignore RPC_E_CHANGED_MODE if caller already initialized COM with MTA.
        // SAFETY: Standard thread-local COM initialization.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        // SAFETY: Creating standard single-threaded Direct2D and shared DirectWrite factories.
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        // SAFETY: Standard in-proc WIC imaging factory creation (v2 preferred, v1 fallback).
        let wic_factory: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER).or_else(
                |_| CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER),
            )?
        };

        let font = "Microsoft YaHei UI";
        let fmt_preedit = create_text_format(
            &dwrite_factory,
            font,
            15.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let fmt_candidate = create_text_format(
            &dwrite_factory,
            font,
            15.0,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let fmt_index = create_text_format(
            &dwrite_factory,
            font,
            13.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let fmt_badge = create_text_format(
            &dwrite_factory,
            font,
            12.0,
            DWRITE_FONT_WEIGHT_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;
        let fmt_small = create_text_format(
            &dwrite_factory,
            font,
            11.5,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;

        Ok(Self {
            d2d_factory,
            dwrite_factory,
            wic_factory,
            fmt_preedit,
            fmt_candidate,
            fmt_index,
            fmt_badge,
            fmt_small,
        })
    }

    /// Create an `ID2D1HwndRenderTarget` attached to a live Win32 window handle.
    pub fn create_hwnd_target(
        &self,
        hwnd: windows::Win32::Foundation::HWND,
        width_px: u32,
        height_px: u32,
        dpi: f32,
    ) -> Result<ID2D1HwndRenderTarget, RenderError> {
        validate_dpi(dpi)?;
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: width_px.max(1),
                height: height_px.max(1),
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        // SAFETY: `hwnd` is a live window handle on the calling thread; structs are fully initialized.
        let target = unsafe {
            self.d2d_factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)?
        };
        // SAFETY: Setting grayscale antialiasing ensures crisp text on both transparent and opaque cards.
        unsafe {
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        Ok(target)
    }

    /// Create a reusable offscreen WIC surface for fast consecutive frame rendering.
    pub fn create_offscreen_surface(
        &self,
        width_px: u32,
        height_px: u32,
        dpi: f32,
    ) -> Result<OffscreenSurface, RenderError> {
        validate_dpi(dpi)?;
        if width_px == 0 || height_px == 0 {
            return Err(RenderError::InvalidDimensions {
                width: width_px,
                height: height_px,
            });
        }
        // SAFETY: Standard WIC bitmap & Direct2D WIC render target creation.
        let bitmap = unsafe {
            self.wic_factory.CreateBitmap(
                width_px,
                height_px,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?
        };
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        // SAFETY: `bitmap` is a valid 32bppPBGRA WIC bitmap matching `rt_props`.
        let target = unsafe {
            self.d2d_factory
                .CreateWicBitmapRenderTarget(&bitmap, &rt_props)?
        };
        // SAFETY: Set grayscale text antialiasing for deterministic offscreen snapshots.
        unsafe {
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        let brushes_light = TargetBrushes::create(&target, &Palette::light())?;
        let brushes_dark = TargetBrushes::create(&target, &Palette::dark())?;
        Ok(OffscreenSurface {
            bitmap,
            target,
            brushes_light,
            brushes_dark,
            width: width_px,
            height: height_px,
            dpi,
        })
    }

    /// Compute exact Candidate Window layout using DirectWrite metrics (`IDWriteTextLayout::GetMetrics`).
    pub fn measure_candidate(
        &self,
        vm: &CandidateViewModel,
        dpi: f32,
    ) -> Result<LayoutMetrics, RenderError> {
        validate_dpi(dpi)?;
        let plan = self.build_candidate_plan(vm, dpi)?;
        Ok(plan.metrics)
    }

    /// Compute exact Clipboard Popup layout using DirectWrite metrics.
    pub fn measure_clipboard(
        &self,
        vm: &ClipboardViewModel,
        dpi: f32,
    ) -> Result<LayoutMetrics, RenderError> {
        validate_dpi(dpi)?;
        let plan = self.build_clipboard_plan(vm, dpi)?;
        Ok(plan.metrics)
    }

    /// Render the Candidate Window onto an existing live `ID2D1RenderTarget` (e.g., HWND target).
    pub fn draw_candidate_to_target(
        &self,
        target: &ID2D1RenderTarget,
        vm: &CandidateViewModel,
        dpi: f32,
    ) -> Result<LayoutMetrics, RenderError> {
        validate_dpi(dpi)?;
        let plan = self.build_candidate_plan(vm, dpi)?;
        let palette = Palette::for_theme(vm.ui.theme);
        let brushes = TargetBrushes::create(target, &palette)?;
        self.paint_candidate_plan(target, &brushes, &plan, None)?;
        Ok(plan.metrics)
    }

    /// Render the Clipboard Popup onto an existing live `ID2D1RenderTarget` (e.g., HWND target).
    pub fn draw_clipboard_to_target(
        &self,
        target: &ID2D1RenderTarget,
        vm: &ClipboardViewModel,
        dpi: f32,
    ) -> Result<LayoutMetrics, RenderError> {
        validate_dpi(dpi)?;
        let plan = self.build_clipboard_plan(vm, dpi)?;
        let palette = Palette::for_theme(vm.theme);
        let brushes = TargetBrushes::create(target, &palette)?;
        self.paint_clipboard_plan(target, &brushes, &plan, None)?;
        Ok(plan.metrics)
    }

    /// Render the Candidate Window onto a pre-allocated reusable `OffscreenSurface` (for high-FPS benchmarks).
    /// Returns `(LayoutMetrics, single_frame_render_duration)`.
    pub fn draw_candidate_into_surface(
        &self,
        surface: &mut OffscreenSurface,
        vm: &CandidateViewModel,
    ) -> Result<(LayoutMetrics, Duration), RenderError> {
        let start = Instant::now();
        let plan = self.build_candidate_plan(vm, surface.dpi)?;
        if plan.metrics.pixel_width > surface.width || plan.metrics.pixel_height > surface.height {
            let new_w = surface.width.max(plan.metrics.pixel_width);
            let new_h = surface.height.max(plan.metrics.pixel_height);
            *surface = self.create_offscreen_surface(new_w, new_h, surface.dpi)?;
        }
        let brushes = surface.brushes_for_theme(vm.ui.theme);
        self.paint_candidate_plan(&surface.target, brushes, &plan, None)?;
        let elapsed = start.elapsed();
        Ok((plan.metrics, elapsed))
    }

    /// Render the Candidate Window to an exact-sized WIC offscreen bitmap at `dpi` and copy out BGRA pixels.
    pub fn render_candidate_offscreen(
        &self,
        vm: &CandidateViewModel,
        dpi: f32,
    ) -> Result<OffscreenFrame, RenderError> {
        self.render_candidate_offscreen_with_pill(vm, dpi, None)
    }

    /// Render the Candidate Window with an optional interpolated selection pill override (for 60Hz glide motion).
    pub fn render_candidate_offscreen_with_pill(
        &self,
        vm: &CandidateViewModel,
        dpi: f32,
        pill_override: Option<PillRect>,
    ) -> Result<OffscreenFrame, RenderError> {
        validate_dpi(dpi)?;
        let start = Instant::now();
        let plan = self.build_candidate_plan(vm, dpi)?;
        let surface = self.create_offscreen_surface(
            plan.metrics.pixel_width,
            plan.metrics.pixel_height,
            dpi,
        )?;
        let brushes = surface.brushes_for_theme(vm.ui.theme);
        self.paint_candidate_plan(&surface.target, brushes, &plan, pill_override)?;
        let bgra_pixels = copy_wic_bitmap_pixels(&surface.bitmap, surface.width, surface.height)?;
        let render_duration = start.elapsed();

        Ok(OffscreenFrame {
            width: surface.width,
            height: surface.height,
            dpi,
            bgra_pixels,
            layout: plan.metrics,
            render_duration,
        })
    }

    /// Render the Clipboard History Popup to an exact-sized WIC offscreen bitmap at `dpi`.
    pub fn render_clipboard_offscreen(
        &self,
        vm: &ClipboardViewModel,
        dpi: f32,
    ) -> Result<OffscreenFrame, RenderError> {
        self.render_clipboard_offscreen_with_pill(vm, dpi, None)
    }

    /// Render the Clipboard History Popup with an optional interpolated selection pill override.
    pub fn render_clipboard_offscreen_with_pill(
        &self,
        vm: &ClipboardViewModel,
        dpi: f32,
        pill_override: Option<PillRect>,
    ) -> Result<OffscreenFrame, RenderError> {
        validate_dpi(dpi)?;
        let start = Instant::now();
        let plan = self.build_clipboard_plan(vm, dpi)?;
        let surface = self.create_offscreen_surface(
            plan.metrics.pixel_width,
            plan.metrics.pixel_height,
            dpi,
        )?;
        let brushes = surface.brushes_for_theme(vm.theme);
        self.paint_clipboard_plan(&surface.target, brushes, &plan, pill_override)?;
        let bgra_pixels = copy_wic_bitmap_pixels(&surface.bitmap, surface.width, surface.height)?;
        let render_duration = start.elapsed();

        Ok(OffscreenFrame {
            width: surface.width,
            height: surface.height,
            dpi,
            bgra_pixels,
            layout: plan.metrics,
            render_duration,
        })
    }

    /// Save an [`OffscreenFrame`] directly to a PNG file using the native Windows Imaging Component (WIC).
    pub fn save_frame_png(
        &self,
        frame: &OffscreenFrame,
        path: impl AsRef<Path>,
    ) -> Result<(), RenderError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let wide_path = HSTRING::from(path_ref.as_os_str());
        // SAFETY: Standard WIC stream + PNG encoder lifecycle on valid pixel buffer.
        unsafe {
            let stream = self.wic_factory.CreateStream()?;
            stream.InitializeFromFilename(&wide_path, GENERIC_WRITE.0)?;

            let encoder = self
                .wic_factory
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;

            let mut frame_encode = None;
            let mut prop_bag = None;
            encoder.CreateNewFrame(&mut frame_encode, &mut prop_bag)?;
            let frame_encode = frame_encode
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
            frame_encode.Initialize(prop_bag.as_ref())?;
            frame_encode.SetSize(frame.width, frame.height)?;

            let mut pixel_format = GUID_WICPixelFormat32bppPBGRA;
            frame_encode.SetPixelFormat(&mut pixel_format)?;

            let stride = frame.width * 4;
            frame_encode.WritePixels(frame.height, stride, &frame.bgra_pixels)?;
            frame_encode.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }

    fn build_candidate_plan(
        &self,
        vm: &CandidateViewModel,
        dpi: f32,
    ) -> Result<CandidatePlan, RenderError> {
        let font_pt = vm.ui.font_size_pt.clamp(12, 24);
        let font_scale = if font_pt == 16 {
            1.0_f32
        } else {
            f32::from(font_pt) / 16.0
        };
        let custom_formats = if font_pt != 16 {
            let font = "Microsoft YaHei UI";
            Some((
                create_text_format(
                    &self.dwrite_factory,
                    font,
                    15.0 * font_scale,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                )?,
                create_text_format(
                    &self.dwrite_factory,
                    font,
                    15.0 * font_scale,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                )?,
                create_text_format(
                    &self.dwrite_factory,
                    font,
                    13.0 * font_scale,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                )?,
            ))
        } else {
            None
        };
        let fmt_preedit = custom_formats
            .as_ref()
            .map(|(p, _, _)| p)
            .unwrap_or(&self.fmt_preedit);
        let fmt_candidate = custom_formats
            .as_ref()
            .map(|(_, c, _)| c)
            .unwrap_or(&self.fmt_candidate);
        let fmt_index = custom_formats
            .as_ref()
            .map(|(_, _, i)| i)
            .unwrap_or(&self.fmt_index);

        let inner_pad_x = 12.0_f32;
        let inner_pad_y = 10.0_f32;
        let pad_x = SHADOW_MARGIN_X + inner_pad_x;
        let pad_y = SHADOW_MARGIN_TOP + inner_pad_y;
        let right_pad = SHADOW_MARGIN_X + inner_pad_x;
        let bottom_pad = SHADOW_MARGIN_BOTTOM + inner_pad_y;
        let top_row_h = (26.0_f32 * font_scale).ceil();
        let divider_gap = 8.0_f32;
        let cand_row_h = if vm.ui.orientation == CandidateOrientation::Vertical {
            (32.0_f32 * font_scale).ceil()
        } else {
            (30.0_f32 * font_scale).ceil()
        };
        let badge_w = 26.0_f32;
        let badge_h = 20.0_f32;

        let mut text_bounds = Vec::new();

        // 1. Mode badge (`中` / `EN`)
        let (badge, preedit_x) = if vm.ui.show_mode_badge {
            let badge_text = vm.mode_badge().to_string();
            let (badge_layout, badge_m_raw) =
                self.measure_text(&badge_text, &self.fmt_badge, 60.0, badge_h)?;
            let badge_actual_w = badge_w.max(badge_m_raw.width.ceil() + 12.0);
            let badge_m = Self::resize_layout_and_measure(&badge_layout, badge_actual_w, badge_h)?;
            let badge_rect = D2D_RECT_F {
                left: pad_x,
                top: pad_y + (top_row_h - badge_h) * 0.5,
                right: pad_x + badge_actual_w,
                bottom: pad_y + (top_row_h + badge_h) * 0.5,
            };
            text_bounds.push(TextBoundsCheck {
                label: format!("mode:{badge_text}"),
                measured_left: badge_m.left,
                measured_top: badge_m.top,
                measured_width: badge_m.width,
                measured_height: badge_m.height,
                box_left: badge_rect.left,
                box_top: badge_rect.top,
                box_width: badge_actual_w,
                box_height: badge_h,
            });
            (Some((badge_rect, badge_layout)), badge_rect.right + 10.0)
        } else {
            (None, pad_x)
        };

        // 2. Preedit string (`ni'hao`)
        let preedit_display = if vm.segmented_preedit.is_empty() {
            " ".to_string()
        } else {
            vm.segmented_preedit.clone()
        };
        let (preedit_layout, preedit_m) =
            self.measure_text(&preedit_display, fmt_preedit, 600.0, top_row_h)?;
        let preedit_w = preedit_m.width.ceil() + 4.0;
        let preedit_rect = D2D_RECT_F {
            left: preedit_x,
            top: pad_y,
            right: preedit_x + preedit_w,
            bottom: pad_y + top_row_h,
        };
        text_bounds.push(TextBoundsCheck {
            label: format!("preedit:{preedit_display}"),
            measured_left: preedit_m.left,
            measured_top: preedit_m.top,
            measured_width: preedit_m.width,
            measured_height: preedit_m.height,
            box_left: preedit_rect.left,
            box_top: preedit_rect.top,
            box_width: preedit_w,
            box_height: top_row_h,
        });

        // 3. Page indicator (`◁ 1/3 ▶`)
        let page_str = if vm.total_pages > 0 {
            let prev_arrow = if vm.has_prev_page { "◀" } else { "◁" };
            let next_arrow = if vm.has_next_page { "▶" } else { "▷" };
            format!(
                "{prev_arrow} {}/{} {next_arrow}",
                vm.page_index + 1,
                vm.total_pages
            )
        } else {
            String::new()
        };
        let page_layout_opt = if !page_str.is_empty() {
            let (layout, m) = self.measure_text(&page_str, &self.fmt_small, 160.0, top_row_h)?;
            Some((page_str, layout, m))
        } else {
            None
        };
        let page_w = page_layout_opt
            .as_ref()
            .map(|(_, _, m)| m.width.ceil() + 8.0)
            .unwrap_or(0.0);

        let top_row_needed_w =
            preedit_rect.right + if page_w > 0.0 { 16.0 + page_w } else { 0.0 } + right_pad;

        // 4. Candidate layout (Single-row Horizontal strip OR Vertical stacked list)
        let is_vertical = vm.ui.orientation == CandidateOrientation::Vertical;
        let compact_horiz = !is_vertical && vm.candidates.len() >= 6;
        let max_text_chars = if !is_vertical && vm.candidates.len() >= 7 {
            12
        } else if compact_horiz {
            14
        } else {
            24
        };
        let max_comment_chars = if compact_horiz { 8 } else { 20 };
        let item_gap = if compact_horiz { 4.0_f32 } else { 6.0_f32 };
        let pill_pad_x = if compact_horiz { 6.0_f32 } else { 8.0_f32 };
        let suppress_horiz_comments = !is_vertical
            && vm.candidates.len() >= 7
            && vm
                .candidates
                .iter()
                .map(|c| c.text.chars().count().min(max_text_chars))
                .sum::<usize>()
                > 44;

        let mut cand_y = pad_y + top_row_h + divider_gap;
        let row_step = cand_row_h + 4.0;
        let mut cursor_x = pad_x;
        let mut max_row_right = pad_x + 140.0;
        let mut candidate_plans = Vec::with_capacity(vm.candidates.len());
        let mut item_rects = Vec::with_capacity(vm.candidates.len());
        let mut max_y = cand_y;

        for (idx, item) in vm.candidates.iter().enumerate() {
            let (idx_layout, idx_m) =
                self.measure_text(&item.index_label, fmt_index, 40.0, cand_row_h)?;
            let display_text = truncate_candidate_display(&item.text, max_text_chars);
            let (txt_layout, txt_m) =
                self.measure_text(&display_text, fmt_candidate, 600.0, cand_row_h)?;
            let comment_opt = if vm.ui.show_candidate_comments && !suppress_horiz_comments {
                if let Some(ref comment) = item.comment {
                    if !comment.is_empty() {
                        let display_comment =
                            truncate_candidate_display(comment, max_comment_chars);
                        let (c_layout, c_m) = self.measure_text(
                            &display_comment,
                            &self.fmt_small,
                            240.0,
                            cand_row_h,
                        )?;
                        Some((display_comment, c_layout, c_m))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let idx_w = idx_m.width.ceil() + 2.0;
            let txt_w = txt_m.width.ceil() + 4.0;
            let comment_w = comment_opt
                .as_ref()
                .map(|(_, _, m)| m.width.ceil() + 8.0)
                .unwrap_or(0.0);
            let pill_w = pill_pad_x + idx_w + 3.0 + txt_w + comment_w + pill_pad_x;

            if is_vertical {
                if idx > 0 {
                    cand_y += row_step;
                }
                cursor_x = pad_x;
            }

            let pill_rect = D2D_RECT_F {
                left: cursor_x,
                top: cand_y,
                right: cursor_x + pill_w,
                bottom: cand_y + cand_row_h,
            };
            let idx_origin = D2D_POINT_2F {
                x: pill_rect.left + pill_pad_x,
                y: cand_y,
            };
            let txt_origin = D2D_POINT_2F {
                x: idx_origin.x + idx_w + 3.0,
                y: cand_y,
            };

            text_bounds.push(TextBoundsCheck {
                label: format!("cand_idx:{}", item.index_label),
                measured_left: idx_m.left,
                measured_top: idx_m.top,
                measured_width: idx_m.width,
                measured_height: idx_m.height,
                box_left: idx_origin.x,
                box_top: cand_y,
                box_width: idx_w,
                box_height: cand_row_h,
            });
            text_bounds.push(TextBoundsCheck {
                label: format!("cand_text:{}", item.text),
                measured_left: txt_m.left,
                measured_top: txt_m.top,
                measured_width: txt_m.width,
                measured_height: txt_m.height,
                box_left: txt_origin.x,
                box_top: cand_y,
                box_width: txt_w,
                box_height: cand_row_h,
            });
            let comment_draw = if let Some((c_text, c_layout, c_m)) = comment_opt {
                let c_x = txt_origin.x + txt_w + 4.0;
                let c_w = c_m.width.ceil() + 4.0;
                text_bounds.push(TextBoundsCheck {
                    label: format!("cand_comment:{c_text}"),
                    measured_left: c_m.left,
                    measured_top: c_m.top,
                    measured_width: c_m.width,
                    measured_height: c_m.height,
                    box_left: c_x,
                    box_top: cand_y,
                    box_width: c_w,
                    box_height: cand_row_h,
                });
                Some((D2D_POINT_2F { x: c_x, y: cand_y }, c_layout))
            } else {
                None
            };
            item_rects.push(HitRect {
                index: idx,
                left: pill_rect.left,
                top: pill_rect.top,
                right: pill_rect.right,
                bottom: pill_rect.bottom,
            });
            candidate_plans.push(CandidateItemPlan {
                pill_rect,
                idx_origin,
                idx_layout,
                txt_origin,
                txt_layout,
                comment_draw,
                is_selected: item.is_selected,
            });

            max_row_right = max_row_right.max(pill_rect.right);
            max_y = cand_y;
            if !is_vertical {
                cursor_x = pill_rect.right + item_gap;
            }
        }

        let cand_row_needed_w = if candidate_plans.is_empty() {
            pad_x + right_pad + 140.0
        } else {
            max_row_right + right_pad
        };

        let logical_width = top_row_needed_w.max(cand_row_needed_w).max(210.0).ceil();
        let logical_height = if candidate_plans.is_empty() {
            (pad_y + top_row_h + divider_gap + cand_row_h + bottom_pad).ceil()
        } else {
            (max_y + cand_row_h + bottom_pad).ceil()
        };

        if is_vertical {
            let full_pill_right = logical_width - right_pad;
            for (plan_item, hit) in candidate_plans.iter_mut().zip(item_rects.iter_mut()) {
                plan_item.pill_rect.right = full_pill_right;
                hit.right = full_pill_right;
            }
        }

        // Position right-aligned page indicator now that final logical_width is known.
        let page_draw = if let Some((label, layout, m)) = page_layout_opt {
            let x =
                (logical_width - right_pad - m.width.ceil() - 2.0).max(preedit_rect.right + 12.0);
            text_bounds.push(TextBoundsCheck {
                label: format!("page:{label}"),
                measured_left: m.left,
                measured_top: m.top,
                measured_width: m.width,
                measured_height: m.height,
                box_left: x,
                box_top: pad_y,
                box_width: m.width.ceil() + 4.0,
                box_height: top_row_h,
            });
            Some((D2D_POINT_2F { x, y: pad_y }, layout))
        } else {
            None
        };

        let selected_pill = candidate_plans
            .iter()
            .find(|c| c.is_selected)
            .map(|c| PillRect {
                left: c.pill_rect.left,
                top: c.pill_rect.top,
                right: c.pill_rect.right,
                bottom: c.pill_rect.bottom,
            });
        let preedit_underline = if vm.segmented_preedit.trim().is_empty() {
            None
        } else {
            Some(D2D_RECT_F {
                left: preedit_rect.left,
                top: pad_y + top_row_h - 1.5,
                right: (preedit_rect.left + preedit_m.width).min(preedit_rect.right),
                bottom: pad_y + top_row_h + 0.5,
            })
        };

        let scale = dpi / BASE_DPI;
        let pixel_width = (logical_width * scale).round().max(1.0) as u32;
        let pixel_height = (logical_height * scale).round().max(1.0) as u32;

        Ok(CandidatePlan {
            mode: vm.mode,
            badge,
            preedit_origin: D2D_POINT_2F {
                x: preedit_rect.left,
                y: preedit_rect.top,
            },
            preedit_layout,
            preedit_underline,
            page_draw,
            divider_y: pad_y + top_row_h + divider_gap * 0.5,
            candidates: candidate_plans,
            metrics: LayoutMetrics {
                logical_width,
                logical_height,
                pixel_width,
                pixel_height,
                dpi,
                item_rects,
                selected_pill,
                text_bounds,
            },
        })
    }

    fn paint_candidate_plan(
        &self,
        target: &ID2D1RenderTarget,
        brushes: &TargetBrushes,
        plan: &CandidatePlan,
        pill_override: Option<PillRect>,
    ) -> Result<(), RenderError> {
        let w = plan.metrics.logical_width;
        let h = plan.metrics.logical_height;

        // SAFETY: Standard Direct2D BeginDraw..EndDraw sequence using valid COM target and brushes.
        unsafe {
            target.BeginDraw();
            target.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: w,
                    bottom: h,
                },
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            target.Clear(Some(&rgba(0, 0, 0, 0.0)));
            paint_card_surface(target, brushes, w, h);

            // Mode badge pill (`中` / `EN`)
            if let Some((badge_rect, badge_layout)) = &plan.badge {
                let badge_rr = D2D1_ROUNDED_RECT {
                    rect: *badge_rect,
                    radiusX: 6.0,
                    radiusY: 6.0,
                };
                let (badge_brush, badge_text_brush) = match plan.mode {
                    InputMode::Chinese => (&brushes.accent_bg, &brushes.accent_fg),
                    InputMode::English => (&brushes.badge_en_bg, &brushes.badge_en_fg),
                };
                target.FillRoundedRectangle(&badge_rr, badge_brush);
                target.DrawTextLayout(
                    D2D_POINT_2F {
                        x: badge_rect.left,
                        y: badge_rect.top,
                    },
                    badge_layout,
                    badge_text_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }

            // Preedit text + sage accent underline
            target.DrawTextLayout(
                plan.preedit_origin,
                &plan.preedit_layout,
                &brushes.ink_primary,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
            if let Some(underline) = plan.preedit_underline {
                let rr = D2D1_ROUNDED_RECT {
                    rect: underline,
                    radiusX: 1.0,
                    radiusY: 1.0,
                };
                target.FillRoundedRectangle(&rr, &brushes.sage_accent);
            }

            // Page indicator
            if let Some((origin, layout)) = &plan.page_draw {
                target.DrawTextLayout(
                    *origin,
                    layout,
                    &brushes.ink_muted,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }

            // Subtle divider line inside card bounds
            target.DrawLine(
                D2D_POINT_2F {
                    x: SHADOW_MARGIN_X + 10.0,
                    y: plan.divider_y,
                },
                D2D_POINT_2F {
                    x: w - SHADOW_MARGIN_X - 10.0,
                    y: plan.divider_y,
                },
                &brushes.divider,
                1.0,
                None,
            );

            // Paint selection pill (either interpolated animation override or settled target)
            if let Some(pill_rect) = pill_override.or(plan.metrics.selected_pill) {
                paint_selection_pill(target, brushes, pill_rect.to_d2d(), 8.0);
            }

            // Candidates
            for cand in &plan.candidates {
                let idx_brush = if cand.is_selected {
                    &brushes.selected_idx
                } else {
                    &brushes.ink_secondary
                };
                target.DrawTextLayout(
                    cand.idx_origin,
                    &cand.idx_layout,
                    idx_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                target.DrawTextLayout(
                    cand.txt_origin,
                    &cand.txt_layout,
                    &brushes.ink_primary,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                if let Some((c_origin, c_layout)) = &cand.comment_draw {
                    target.DrawTextLayout(
                        *c_origin,
                        c_layout,
                        &brushes.ink_muted,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }

            target.PopAxisAlignedClip();
            target.EndDraw(None, None)?;
        }
        Ok(())
    }

    fn build_clipboard_plan(
        &self,
        vm: &ClipboardViewModel,
        dpi: f32,
    ) -> Result<ClipboardPlan, RenderError> {
        let inner_pad_x = 12.0_f32;
        let inner_pad_y = 10.0_f32;
        let pad_x = SHADOW_MARGIN_X + inner_pad_x;
        let pad_y = SHADOW_MARGIN_TOP + inner_pad_y;
        let right_pad = SHADOW_MARGIN_X + inner_pad_x;
        let bottom_pad = SHADOW_MARGIN_BOTTOM + inner_pad_y;
        let header_h = 26.0_f32;
        let row_h = 30.0_f32;
        let row_gap = 4.0_f32;
        let footer_h = 20.0_f32;

        let mut text_bounds = Vec::new();
        let mut item_rects = Vec::new();

        // Header title + E2EE status pill
        let title_str = "TactInput E2EE 剪贴板";
        let (title_layout, title_m) =
            self.measure_text(title_str, &self.fmt_preedit, 320.0, header_h)?;
        let title_w = title_m.width.ceil() + 4.0;
        let title_origin = D2D_POINT_2F { x: pad_x, y: pad_y };
        text_bounds.push(TextBoundsCheck {
            label: "clipboard_title".to_string(),
            measured_left: title_m.left,
            measured_top: title_m.top,
            measured_width: title_m.width,
            measured_height: title_m.height,
            box_left: title_origin.x,
            box_top: title_origin.y,
            box_width: title_w,
            box_height: header_h,
        });

        let status_str = vm.status_badge();
        let (status_layout, status_m_raw) =
            self.measure_text(&status_str, &self.fmt_badge, 320.0, 20.0)?;
        let status_pill_w = status_m_raw.width.ceil() + 18.0;
        let status_m = Self::resize_layout_and_measure(&status_layout, status_pill_w, 20.0)?;
        let header_needed_w = pad_x + title_w + 16.0 + status_pill_w + right_pad;

        // Measure all clipboard rows to derive natural width without truncation.
        let mut raw_rows = Vec::with_capacity(vm.entries.len());
        let mut max_row_w = 0.0_f32;
        for (idx, item) in vm.entries.iter().enumerate() {
            let (idx_layout, idx_m) =
                self.measure_text(&item.index_label, &self.fmt_index, 36.0, row_h)?;
            let (txt_layout, txt_m) =
                self.measure_text(&item.preview_text, &self.fmt_candidate, 460.0, row_h)?;
            let (src_layout, src_m) =
                self.measure_text(&item.source_label, &self.fmt_small, 140.0, 20.0)?;

            let idx_w = idx_m.width.ceil() + 4.0;
            let txt_w = txt_m.width.ceil() + 6.0;
            let src_pill_w = src_m.width.ceil() + 12.0;
            let needed_w = pad_x + 8.0 + idx_w + 6.0 + txt_w + 14.0 + src_pill_w + 8.0 + right_pad;
            max_row_w = max_row_w.max(needed_w);

            raw_rows.push((
                idx,
                item.clone(),
                idx_layout,
                idx_m,
                idx_w,
                txt_layout,
                txt_m,
                txt_w,
                src_layout,
                src_m,
                src_pill_w,
            ));
        }

        // Optional notice / empty banner
        let notice_str = vm.notice.clone().or_else(|| {
            if vm.entries.is_empty() {
                Some("暂无加密剪贴板历史".to_string())
            } else {
                None
            }
        });
        let notice_measured = if let Some(ref text) = notice_str {
            let (layout, m) = self.measure_text(text, &self.fmt_small, 420.0, 26.0)?;
            Some((text.clone(), layout, m))
        } else {
            None
        };
        let notice_w = notice_measured
            .as_ref()
            .map(|(_, _, m)| pad_x + right_pad + m.width.ceil() + 12.0)
            .unwrap_or(0.0);

        let footer_str = "↑ ↓ 导航 · 1-9 直选 · ↵ 粘贴 · Esc 关闭";
        let (footer_layout, footer_m) =
            self.measure_text(footer_str, &self.fmt_small, 440.0, footer_h)?;
        let footer_needed_w = pad_x + right_pad + footer_m.width.ceil() + 8.0;

        let logical_width = header_needed_w
            .max(max_row_w)
            .max(notice_w)
            .max(footer_needed_w)
            .max(330.0)
            .ceil();

        let status_rect = D2D_RECT_F {
            left: logical_width - right_pad - status_pill_w,
            top: pad_y + (header_h - 20.0) * 0.5,
            right: logical_width - right_pad,
            bottom: pad_y + (header_h + 20.0) * 0.5,
        };
        text_bounds.push(TextBoundsCheck {
            label: format!("status:{status_str}"),
            measured_left: status_m.left,
            measured_top: status_m.top,
            measured_width: status_m.width,
            measured_height: status_m.height,
            box_left: status_rect.left,
            box_top: status_rect.top,
            box_width: status_pill_w,
            box_height: 20.0,
        });

        let divider_y = pad_y + header_h + 4.0;
        let mut cursor_y = divider_y + 6.0;
        let mut rows = Vec::with_capacity(raw_rows.len());

        for (
            idx,
            item,
            idx_layout,
            idx_m,
            idx_w,
            txt_layout,
            txt_m,
            txt_w,
            src_layout,
            src_m,
            src_pill_w,
        ) in raw_rows
        {
            let row_rect = D2D_RECT_F {
                left: pad_x,
                top: cursor_y,
                right: logical_width - right_pad,
                bottom: cursor_y + row_h,
            };
            let idx_origin = D2D_POINT_2F {
                x: row_rect.left + 8.0,
                y: cursor_y,
            };
            let txt_origin = D2D_POINT_2F {
                x: idx_origin.x + idx_w + 6.0,
                y: cursor_y,
            };
            let src_rect = D2D_RECT_F {
                left: row_rect.right - 8.0 - src_pill_w,
                top: cursor_y + (row_h - 20.0) * 0.5,
                right: row_rect.right - 8.0,
                bottom: cursor_y + (row_h + 20.0) * 0.5,
            };
            let src_origin = D2D_POINT_2F {
                x: src_rect.left + 6.0,
                y: src_rect.top,
            };

            text_bounds.push(TextBoundsCheck {
                label: format!("clip_idx:{}", item.index_label),
                measured_left: idx_m.left,
                measured_top: idx_m.top,
                measured_width: idx_m.width,
                measured_height: idx_m.height,
                box_left: idx_origin.x,
                box_top: cursor_y,
                box_width: idx_w,
                box_height: row_h,
            });
            text_bounds.push(TextBoundsCheck {
                label: format!("clip_text:{}", item.preview_text),
                measured_left: txt_m.left,
                measured_top: txt_m.top,
                measured_width: txt_m.width,
                measured_height: txt_m.height,
                box_left: txt_origin.x,
                box_top: cursor_y,
                box_width: txt_w,
                box_height: row_h,
            });
            text_bounds.push(TextBoundsCheck {
                label: format!("clip_src:{}", item.source_label),
                measured_left: src_m.left,
                measured_top: src_m.top,
                measured_width: src_m.width,
                measured_height: src_m.height,
                box_left: src_origin.x,
                box_top: src_rect.top,
                box_width: src_pill_w - 6.0,
                box_height: 20.0,
            });

            item_rects.push(HitRect {
                index: idx,
                left: row_rect.left,
                top: row_rect.top,
                right: row_rect.right,
                bottom: row_rect.bottom,
            });

            rows.push(ClipboardRowPlan {
                row_rect,
                idx_origin,
                idx_layout,
                txt_origin,
                txt_layout,
                src_rect,
                src_origin,
                src_layout,
                is_selected: item.is_selected,
            });
            cursor_y += row_h + row_gap;
        }

        let notice_draw = if let Some((label, layout, m)) = notice_measured {
            let origin = D2D_POINT_2F {
                x: pad_x + 4.0,
                y: cursor_y,
            };
            text_bounds.push(TextBoundsCheck {
                label: format!("notice:{label}"),
                measured_left: m.left,
                measured_top: m.top,
                measured_width: m.width,
                measured_height: m.height,
                box_left: origin.x,
                box_top: origin.y,
                box_width: m.width.ceil() + 4.0,
                box_height: 26.0,
            });
            cursor_y += 28.0;
            Some((origin, layout))
        } else {
            None
        };

        let footer_divider_y = cursor_y + 2.0;
        let footer_origin = D2D_POINT_2F {
            x: pad_x,
            y: footer_divider_y + 4.0,
        };
        text_bounds.push(TextBoundsCheck {
            label: "clipboard_footer".to_string(),
            measured_left: footer_m.left,
            measured_top: footer_m.top,
            measured_width: footer_m.width,
            measured_height: footer_m.height,
            box_left: footer_origin.x,
            box_top: footer_origin.y,
            box_width: footer_m.width.ceil() + 4.0,
            box_height: footer_h,
        });

        let logical_height = (footer_origin.y + footer_h + bottom_pad).ceil();
        let scale = dpi / BASE_DPI;
        let pixel_width = (logical_width * scale).round().max(1.0) as u32;
        let pixel_height = (logical_height * scale).round().max(1.0) as u32;

        let status_is_connected =
            vm.daemon_online && !matches!(vm.sync_state, SyncConnectionState::Disconnected);
        let selected_pill = rows.iter().find(|r| r.is_selected).map(|r| PillRect {
            left: r.row_rect.left,
            top: r.row_rect.top,
            right: r.row_rect.right,
            bottom: r.row_rect.bottom,
        });

        Ok(ClipboardPlan {
            title_origin,
            title_layout,
            status_rect,
            status_layout,
            status_is_connected,
            divider_y,
            rows,
            notice_draw,
            footer_divider_y,
            footer_origin,
            footer_layout,
            metrics: LayoutMetrics {
                logical_width,
                logical_height,
                pixel_width,
                pixel_height,
                dpi,
                item_rects,
                selected_pill,
                text_bounds,
            },
        })
    }

    fn paint_clipboard_plan(
        &self,
        target: &ID2D1RenderTarget,
        brushes: &TargetBrushes,
        plan: &ClipboardPlan,
        pill_override: Option<PillRect>,
    ) -> Result<(), RenderError> {
        let w = plan.metrics.logical_width;
        let h = plan.metrics.logical_height;

        // SAFETY: Valid Direct2D draw pass over live target and brushes.
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&rgba(0, 0, 0, 0.0)));
            paint_card_surface(target, brushes, w, h);

            // Header title
            target.DrawTextLayout(
                plan.title_origin,
                &plan.title_layout,
                &brushes.ink_primary,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );

            // E2EE status pill
            let status_rr = D2D1_ROUNDED_RECT {
                rect: plan.status_rect,
                radiusX: 10.0,
                radiusY: 10.0,
            };
            let status_brush = if plan.status_is_connected {
                &brushes.badge_online_bg
            } else {
                &brushes.badge_offline_bg
            };
            target.FillRoundedRectangle(&status_rr, status_brush);
            target.DrawTextLayout(
                D2D_POINT_2F {
                    x: plan.status_rect.left,
                    y: plan.status_rect.top,
                },
                &plan.status_layout,
                &brushes.badge_status_fg,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );

            // Header divider
            target.DrawLine(
                D2D_POINT_2F {
                    x: SHADOW_MARGIN_X + 10.0,
                    y: plan.divider_y,
                },
                D2D_POINT_2F {
                    x: w - SHADOW_MARGIN_X - 10.0,
                    y: plan.divider_y,
                },
                &brushes.divider,
                1.0,
                None,
            );

            // Paint selection pill (either interpolated animation override or settled target)
            if let Some(pill_rect) = pill_override.or(plan.metrics.selected_pill) {
                paint_selection_pill(target, brushes, pill_rect.to_d2d(), 8.0);
            }

            // Clipboard rows
            for row in &plan.rows {
                let idx_brush = if row.is_selected {
                    &brushes.selected_idx
                } else {
                    &brushes.ink_secondary
                };
                target.DrawTextLayout(
                    row.idx_origin,
                    &row.idx_layout,
                    idx_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                target.DrawTextLayout(
                    row.txt_origin,
                    &row.txt_layout,
                    &brushes.ink_primary,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );

                let tag_rr = D2D1_ROUNDED_RECT {
                    rect: row.src_rect,
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                target.FillRoundedRectangle(&tag_rr, &brushes.tag_bg);
                target.DrawTextLayout(
                    row.src_origin,
                    &row.src_layout,
                    &brushes.ink_secondary,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }

            if let Some((origin, layout)) = &plan.notice_draw {
                target.DrawTextLayout(
                    *origin,
                    layout,
                    &brushes.ink_secondary,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }

            // Footer divider + hint
            target.DrawLine(
                D2D_POINT_2F {
                    x: SHADOW_MARGIN_X + 10.0,
                    y: plan.footer_divider_y,
                },
                D2D_POINT_2F {
                    x: w - SHADOW_MARGIN_X - 10.0,
                    y: plan.footer_divider_y,
                },
                &brushes.divider,
                1.0,
                None,
            );
            target.DrawTextLayout(
                plan.footer_origin,
                &plan.footer_layout,
                &brushes.ink_muted,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );

            target.EndDraw(None, None)?;
        }
        Ok(())
    }

    fn measure_text(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        max_width: f32,
        max_height: f32,
    ) -> Result<(IDWriteTextLayout, DWRITE_TEXT_METRICS), RenderError> {
        let mut stack_buf = [0u16; 128];
        let layout = if text.len() <= 64 {
            let mut n = 0usize;
            for u in text.encode_utf16() {
                if n < stack_buf.len() {
                    stack_buf[n] = u;
                    n += 1;
                } else {
                    n = usize::MAX;
                    break;
                }
            }
            if n <= stack_buf.len() {
                // SAFETY: `stack_buf[..n]` is valid UTF-16 passed by length; `format` is a live COM object.
                unsafe {
                    self.dwrite_factory.CreateTextLayout(
                        &stack_buf[..n],
                        format,
                        max_width,
                        max_height,
                    )?
                }
            } else {
                let utf16: Vec<u16> = text.encode_utf16().collect();
                unsafe {
                    self.dwrite_factory
                        .CreateTextLayout(&utf16, format, max_width, max_height)?
                }
            }
        } else {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            // SAFETY: `utf16` slice is valid UTF-16 passed by length; `format` is a live COM object.
            unsafe {
                self.dwrite_factory
                    .CreateTextLayout(&utf16, format, max_width, max_height)?
            }
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is valid mutable out-struct.
        unsafe {
            layout.GetMetrics(&mut metrics)?;
        }
        Ok((layout, metrics))
    }

    fn resize_layout_and_measure(
        layout: &IDWriteTextLayout,
        max_width: f32,
        max_height: f32,
    ) -> Result<DWRITE_TEXT_METRICS, RenderError> {
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: Resizing layout box before re-measuring centered glyph alignment.
        unsafe {
            layout.SetMaxWidth(max_width)?;
            layout.SetMaxHeight(max_height)?;
            layout.GetMetrics(&mut metrics)?;
        }
        Ok(metrics)
    }
}

struct CandidateItemPlan {
    pill_rect: D2D_RECT_F,
    idx_origin: D2D_POINT_2F,
    idx_layout: IDWriteTextLayout,
    txt_origin: D2D_POINT_2F,
    txt_layout: IDWriteTextLayout,
    comment_draw: Option<(D2D_POINT_2F, IDWriteTextLayout)>,
    is_selected: bool,
}

struct CandidatePlan {
    mode: InputMode,
    badge: Option<(D2D_RECT_F, IDWriteTextLayout)>,
    preedit_origin: D2D_POINT_2F,
    preedit_layout: IDWriteTextLayout,
    preedit_underline: Option<D2D_RECT_F>,
    page_draw: Option<(D2D_POINT_2F, IDWriteTextLayout)>,
    divider_y: f32,
    candidates: Vec<CandidateItemPlan>,
    metrics: LayoutMetrics,
}

unsafe fn paint_card_surface(
    target: &ID2D1RenderTarget,
    brushes: &TargetBrushes,
    total_w: f32,
    total_h: f32,
) {
    let left = SHADOW_MARGIN_X;
    let top = SHADOW_MARGIN_TOP;
    let right = total_w - SHADOW_MARGIN_X;
    let bottom = total_h - SHADOW_MARGIN_BOTTOM;

    // Fast single-pass perimeter elevation shadow (zero interior fill overdraw on WARP -> P99 < 8ms)
    let sh = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: (left - 1.0).max(0.5),
            top: (top + 0.6).max(0.5),
            right: (right + 1.0).min(total_w - 0.5),
            bottom: (bottom + 1.6).min(total_h - 0.5),
        },
        radiusX: 13.0,
        radiusY: 13.0,
    };
    target.DrawRoundedRectangle(&sh, &brushes.shadow_inner, 2.5, None);

    let card = D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: left + 0.5,
            top: top + 0.5,
            right: right - 0.5,
            bottom: bottom - 0.5,
        },
        radiusX: 12.0,
        radiusY: 12.0,
    };
    target.FillRoundedRectangle(&card, &brushes.card_bg);
    target.DrawRoundedRectangle(&card, &brushes.card_border, 1.0, None);
    target.DrawLine(
        D2D_POINT_2F {
            x: left + 12.0,
            y: top + 1.5,
        },
        D2D_POINT_2F {
            x: right - 12.0,
            y: top + 1.5,
        },
        &brushes.card_rim_hi,
        1.0,
        None,
    );
}

unsafe fn paint_selection_pill(
    target: &ID2D1RenderTarget,
    brushes: &TargetBrushes,
    rect: D2D_RECT_F,
    radius: f32,
) {
    let pill = D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    };
    target.FillRoundedRectangle(&pill, &brushes.selected_bg);
    target.DrawRoundedRectangle(&pill, &brushes.selected_border, 1.0, None);

    // Tactile 2.5px sage vertical accent indicator along the left edge of the selected pill
    let pill_h = rect.bottom - rect.top;
    if pill_h > 12.0 {
        let bar = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: rect.left + 2.0,
                top: rect.top + 5.5,
                right: rect.left + 4.5,
                bottom: rect.bottom - 5.5,
            },
            radiusX: 1.25,
            radiusY: 1.25,
        };
        target.FillRoundedRectangle(&bar, &brushes.sage_accent);
    }
}

struct ClipboardRowPlan {
    row_rect: D2D_RECT_F,
    idx_origin: D2D_POINT_2F,
    idx_layout: IDWriteTextLayout,
    txt_origin: D2D_POINT_2F,
    txt_layout: IDWriteTextLayout,
    src_rect: D2D_RECT_F,
    src_origin: D2D_POINT_2F,
    src_layout: IDWriteTextLayout,
    is_selected: bool,
}

struct ClipboardPlan {
    title_origin: D2D_POINT_2F,
    title_layout: IDWriteTextLayout,
    status_rect: D2D_RECT_F,
    status_layout: IDWriteTextLayout,
    status_is_connected: bool,
    divider_y: f32,
    rows: Vec<ClipboardRowPlan>,
    notice_draw: Option<(D2D_POINT_2F, IDWriteTextLayout)>,
    footer_divider_y: f32,
    footer_origin: D2D_POINT_2F,
    footer_layout: IDWriteTextLayout,
    metrics: LayoutMetrics,
}

fn create_text_format(
    factory: &IDWriteFactory,
    font_family: &str,
    font_size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    alignment: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, RenderError> {
    let family_w: Vec<u16> = font_family
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let locale_w: Vec<u16> = "zh-CN".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Null-terminated UTF-16 family and locale strings; valid DirectWrite factory.
    let fmt = unsafe {
        factory.CreateTextFormat(
            PCWSTR(family_w.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font_size,
            PCWSTR(locale_w.as_ptr()),
        )?
    };
    // SAFETY: Configuring standard alignment and single-line non-wrapping layout on newly created format.
    unsafe {
        fmt.SetTextAlignment(alignment)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        fmt.SetReadingDirection(DWRITE_READING_DIRECTION_LEFT_TO_RIGHT)?;
    }
    Ok(fmt)
}

fn copy_wic_bitmap_pixels(
    bitmap: &IWICBitmap,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, RenderError> {
    let stride = width
        .checked_mul(4)
        .ok_or(RenderError::InvalidDimensions { width, height })?;
    let total_bytes = (stride as usize)
        .checked_mul(height as usize)
        .ok_or(RenderError::InvalidDimensions { width, height })?;
    let mut pixels = vec![0u8; total_bytes];
    let rect = WICRect {
        X: 0,
        Y: 0,
        Width: width as i32,
        Height: height as i32,
    };
    // SAFETY: `pixels` buffer is exactly `stride * height` bytes matching `rect` on 32bppPBGRA bitmap.
    unsafe {
        bitmap.CopyPixels(&rect, stride, &mut pixels)?;
    }
    Ok(pixels)
}

fn truncate_candidate_display(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

fn validate_dpi(dpi: f32) -> Result<(), RenderError> {
    if !dpi.is_finite() || !(48.0..=960.0).contains(&dpi) {
        return Err(RenderError::InvalidDpi(dpi));
    }
    Ok(())
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a,
    }
}

/// Helper to cast an `ID2D1HwndRenderTarget` to its base `ID2D1RenderTarget`.
pub fn hwnd_as_render_target(
    hwnd_rt: &ID2D1HwndRenderTarget,
) -> Result<ID2D1RenderTarget, RenderError> {
    Ok(hwnd_rt.cast()?)
}
