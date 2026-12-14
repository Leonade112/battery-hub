//! 4x supersampled anti-aliased Win32 system tray icon renderer.
//!
//! - Uses Per-Monitor DPI v2 + `GetSystemMetricsForDpi(SM_CXSMICON, dpi)`.
//! - Renders crisp bold digits (`0`..`99`, compact unclipped `100`, offline `--`) at 4x resolution
//!   onto a grayscale DIB, optically centers by ink bounding box, downsamples via 4x4 box filter,
//!   and adds a thin bottom status bar (white/dark auto-adaptive, green charging, red <= 20%).
//! - Strictly frees all temporary GDI objects (`HDC`, `HBITMAP`, `HFONT`) via RAII before returning
//!   the final `HICON` so GDI handle count stays completely flat.

use std::ffi::c_void;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_BITFIELDS, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BITMAPV5HEADER,
    CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_LEFT, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE,
    DT_TOP, DeleteDC, DeleteObject, DrawTextW, FF_SWISS, FW_MEDIUM, GdiFlush, HBITMAP, HDC,
    HGDIOBJ, OUT_TT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RegCloseKey, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, CreateIconIndirect, FindWindowW, HICON, ICONINFO, IDI_APPLICATION, LoadIconW,
    SM_CXSMICON,
};
use windows::core::w;

use crate::registry::Brand;

/// Supersampling factor (4x4 = 16 subpixels averaged per final icon pixel).
pub const SUPERSAMPLE_SCALE: usize = 4;

/// RGB color triple.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Visual state represented by one tray icon slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconVisualState {
    pub percent: Option<u8>,
    pub charging: bool,
    pub sleeping: bool,
}

/// Optional top-edge identification cue rendered ONLY when 2+ mice share Tray Icon Only mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayDeviceBadge {
    pub tag: [char; 2],
    pub accent: Rgb,
}

/// Distinct, Win11-harmonized accent color per brand & per-brand occurrence index so multiple
/// mice (even two mice from the same brand) are immediately distinguishable in Tray Icon Only mode.
pub const fn brand_accent_color(brand: Brand, brand_slot: usize, light_taskbar: bool) -> Rgb {
    let alt = (brand_slot % 2) == 1;
    match (brand, alt, light_taskbar) {
        (Brand::Pulsar, false, true) => Rgb::new(0x00, 0x67, 0xC0),
        (Brand::Pulsar, false, false) => Rgb::new(0x4C, 0xC2, 0xFF),
        (Brand::Pulsar, true, true) => Rgb::new(0x00, 0x89, 0x7B),
        (Brand::Pulsar, true, false) => Rgb::new(0x4D, 0xD0, 0xE1),

        (Brand::Scyrox, false, true) => Rgb::new(0x7B, 0x42, 0xBC),
        (Brand::Scyrox, false, false) => Rgb::new(0xC0, 0x99, 0xFF),
        (Brand::Scyrox, true, true) => Rgb::new(0x3F, 0x51, 0xB5),
        (Brand::Scyrox, true, false) => Rgb::new(0x8C, 0x9E, 0xFF),

        (Brand::Atk, false, true) => Rgb::new(0xD9, 0x6B, 0x00),
        (Brand::Atk, false, false) => Rgb::new(0xFF, 0xB0, 0x4D),
        (Brand::Atk, true, true) => Rgb::new(0xB5, 0x82, 0x00),
        (Brand::Atk, true, false) => Rgb::new(0xFF, 0xD5, 0x4F),

        (Brand::Wlmouse, false, true) => Rgb::new(0xC9, 0x2A, 0x5B),
        (Brand::Wlmouse, false, false) => Rgb::new(0xFF, 0x6B, 0x9D),
        (Brand::Wlmouse, true, true) => Rgb::new(0xD8, 0x43, 0x15),
        (Brand::Wlmouse, true, false) => Rgb::new(0xFF, 0x8A, 0x65),

        (Brand::Lamzu, false, true) => Rgb::new(0x00, 0x83, 0x8F),
        (Brand::Lamzu, false, false) => Rgb::new(0x4D, 0xE1, 0xEC),
        (Brand::Lamzu, true, true) => Rgb::new(0x00, 0x69, 0x5C),
        (Brand::Lamzu, true, false) => Rgb::new(0x64, 0xFF, 0xDA),

        (Brand::Zowie, false, true) => Rgb::new(0xB7, 0x1C, 0x1C),
        (Brand::Zowie, false, false) => Rgb::new(0xFF, 0x6E, 0x6E),
        (Brand::Zowie, true, true) => Rgb::new(0x88, 0x0E, 0x4F),
        (Brand::Zowie, true, false) => Rgb::new(0xFF, 0x80, 0xAB),

        (Brand::Mchose, false, true) => Rgb::new(0x5E, 0x35, 0xB1),
        (Brand::Mchose, false, false) => Rgb::new(0xB3, 0x88, 0xFF),
        (Brand::Mchose, true, true) => Rgb::new(0x28, 0x35, 0x93),
        (Brand::Mchose, true, false) => Rgb::new(0x8C, 0x9E, 0xFF),

        (Brand::Razer, false, true) => Rgb::new(0x1B, 0x8A, 0x2D),
        (Brand::Razer, false, false) => Rgb::new(0x44, 0xD6, 0x2C),
        (Brand::Razer, true, true) => Rgb::new(0x2E, 0x7D, 0x32),
        (Brand::Razer, true, false) => Rgb::new(0x69, 0xF0, 0xAE),

        (Brand::Logitech, false, true) => Rgb::new(0x00, 0x78, 0xD4),
        (Brand::Logitech, false, false) => Rgb::new(0x00, 0xB8, 0xFC),
        (Brand::Logitech, true, true) => Rgb::new(0x02, 0x77, 0xBD),
        (Brand::Logitech, true, false) => Rgb::new(0x40, 0xC4, 0xFF),

        (Brand::Vgn, false, true) => Rgb::new(0x00, 0x79, 0x6B),
        (Brand::Vgn, false, false) => Rgb::new(0x26, 0xA6, 0x9A),
        (Brand::Vgn, true, true) => Rgb::new(0x00, 0x69, 0x5C),
        (Brand::Vgn, true, false) => Rgb::new(0x80, 0xCB, 0xC4),

        (Brand::Finalmouse, false, true) => Rgb::new(0xAD, 0x14, 0x57),
        (Brand::Finalmouse, false, false) => Rgb::new(0xF0, 0x62, 0x92),
        (Brand::Finalmouse, true, true) => Rgb::new(0x6A, 0x1B, 0x9A),
        (Brand::Finalmouse, true, false) => Rgb::new(0xBA, 0x68, 0xC8),

        (Brand::Rapoo, false, true) => Rgb::new(0x15, 0x65, 0xC0),
        (Brand::Rapoo, false, false) => Rgb::new(0x64, 0xB5, 0xF6),
        (Brand::Rapoo, true, true) => Rgb::new(0x28, 0x35, 0x93),
        (Brand::Rapoo, true, false) => Rgb::new(0x79, 0x86, 0xCB),

        (Brand::AsusRog, false, true) => Rgb::new(0xC6, 0x28, 0x28),
        (Brand::AsusRog, false, false) => Rgb::new(0xFF, 0x52, 0x52),
        (Brand::AsusRog, true, true) => Rgb::new(0xAD, 0x14, 0x57),
        (Brand::AsusRog, true, false) => Rgb::new(0xFF, 0x40, 0x81),

        (Brand::EndgameGear, false, true) => Rgb::new(0x37, 0x47, 0x4F),
        (Brand::EndgameGear, false, false) => Rgb::new(0x90, 0xA4, 0xAE),
        (Brand::EndgameGear, true, true) => Rgb::new(0x45, 0x5A, 0x64),
        (Brand::EndgameGear, true, false) => Rgb::new(0xB0, 0xBE, 0xC5),

        (Brand::Vaxee, false, true) => Rgb::new(0xEF, 0x6C, 0x00),
        (Brand::Vaxee, false, false) => Rgb::new(0xFF, 0xAB, 0x40),
        (Brand::Vaxee, true, true) => Rgb::new(0xE6, 0x51, 0x00),
        (Brand::Vaxee, true, false) => Rgb::new(0xFF, 0xD1, 0x80),

        (Brand::Ninjutso, false, true) => Rgb::new(0x6A, 0x1B, 0x9A),
        (Brand::Ninjutso, false, false) => Rgb::new(0xCE, 0x93, 0xD8),
        (Brand::Ninjutso, true, true) => Rgb::new(0x4A, 0x14, 0x8C),
        (Brand::Ninjutso, true, false) => Rgb::new(0xEA, 0x80, 0xFC),
    }
}

struct OwnedDc(HDC);
impl Drop for OwnedDc {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct OwnedGdiObj(HGDIOBJ);
impl Drop for OwnedGdiObj {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(self.0);
            }
        }
    }
}

/// Formats the short text drawn inside the tray icon (`100`, `75`, `5`, `--`).
pub fn format_icon_label(percent: Option<u8>) -> String {
    match percent {
        Some(p) => p.min(100).to_string(),
        None => "--".to_string(),
    }
}

/// Selects `(text_color, bottom_bar_color)` adapting to taskbar light/dark theme and battery state.
/// Matches the Win11 Fluent palette used by the taskbar widget (`widget_render.rs`):
/// - Normal: soft charcoal `#1F1F1F` / `#F3F3F3` text + Fluent blue `#0067C0` / `#4CC2FF` micro bar
/// - Charging: emerald green text & bar
/// - Low (<= 20%): alert red text & bar
/// - Sleeping: muted gray text + translucent Fluent blue bar
pub fn select_icon_colors(state: IconVisualState, light_taskbar: bool) -> (Rgb, Option<Rgb>) {
    let Some(pct) = state.percent else {
        let muted = if light_taskbar {
            Rgb::new(0x66, 0x66, 0x66)
        } else {
            Rgb::new(0xA6, 0xA6, 0xA6)
        };
        return (muted, None);
    };

    if state.charging {
        let green = if light_taskbar {
            Rgb::new(0x10, 0x7C, 0x10)
        } else {
            Rgb::new(0x2E, 0xC4, 0x59)
        };
        return (green, Some(green));
    }

    if pct <= 20 {
        let red = if light_taskbar {
            Rgb::new(0xD1, 0x34, 0x38)
        } else {
            Rgb::new(0xE8, 0x4C, 0x50)
        };
        return (red, Some(red));
    }

    let fluent_blue = if light_taskbar {
        Rgb::new(0x00, 0x67, 0xC0)
    } else {
        Rgb::new(0x4C, 0xC2, 0xFF)
    };

    if state.sleeping {
        let dim = if light_taskbar {
            Rgb::new(0x66, 0x66, 0x66)
        } else {
            Rgb::new(0xA6, 0xA6, 0xA6)
        };
        return (dim, Some(fluent_blue));
    }

    let fg = if light_taskbar {
        Rgb::new(0x1F, 0x1F, 0x1F)
    } else {
        Rgb::new(0xF3, 0xF3, 0xF3)
    };
    (fg, Some(fluent_blue))
}

/// Finds tight ink bounding box `(min_x, min_y, max_x, max_y)` (inclusive) of non-zero alpha pixels.
pub fn find_ink_bounds(
    alpha: &[u8],
    width: usize,
    height: usize,
) -> Option<(usize, usize, usize, usize)> {
    if alpha.len() < width * height || width == 0 || height == 0 {
        return None;
    }
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;

    for y in 0..height {
        let row = &alpha[y * width..(y + 1) * width];
        for (x, &a) in row.iter().enumerate() {
            if a > 0 {
                found = true;
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }
    found.then_some((min_x, min_y, max_x, max_y))
}

/// Downsamples a `4*dst_w x 4*dst_h` grayscale coverage buffer to `dst_w x dst_h` using a 4x4 box filter.
pub fn downsample_4x_box(hi: &[u8], hi_w: usize, hi_h: usize) -> Vec<u8> {
    let dst_w = hi_w / SUPERSAMPLE_SCALE;
    let dst_h = hi_h / SUPERSAMPLE_SCALE;
    let mut out = vec![0u8; dst_w * dst_h];
    if hi.len() < hi_w * hi_h || dst_w == 0 || dst_h == 0 {
        return out;
    }
    for dy in 0..dst_h {
        let sy0 = dy * SUPERSAMPLE_SCALE;
        for dx in 0..dst_w {
            let sx0 = dx * SUPERSAMPLE_SCALE;
            let mut sum = 0u32;
            for oy in 0..SUPERSAMPLE_SCALE {
                let row = (sy0 + oy) * hi_w + sx0;
                for ox in 0..SUPERSAMPLE_SCALE {
                    sum += u32::from(hi[row + ox]);
                }
            }
            // Round to nearest: (sum + 8) / 16
            out[dy * dst_w + dx] = ((sum + 8) / 16).min(255) as u8;
        }
    }
    out
}

#[inline]
fn premul_bgra_u32(c: Rgb, a: u8) -> u32 {
    if a == 0 {
        return 0;
    }
    let af = u32::from(a);
    let r = (u32::from(c.r) * af + 127) / 255;
    let g = (u32::from(c.g) * af + 127) / 255;
    let b = (u32::from(c.b) * af + 127) / 255;
    (af << 24) | (r << 16) | (g << 8) | b
}

/// Alpha-composites a premultiplied `src` pixel over a premultiplied `dst` pixel.
#[inline]
fn blend_premul_over(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 0 {
        return dst;
    }
    if sa == 255 || (dst >> 24) == 0 {
        return src;
    }
    let inv = 255 - sa;
    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;

    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(oa);
    let og = (sg + (dg * inv + 127) / 255).min(oa);
    let ob = (sb + (db * inv + 127) / 255).min(oa);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

/// Bottom micro progress bar geometry in 4x subpixels: `(bar_x0_hi, bar_x1_hi, bar_y0_hi, bar_y1_hi)`.
fn micro_bar_bounds_hi(size: usize) -> (f32, f32, f32, f32) {
    let hi = (size * SUPERSAMPLE_SCALE) as f32;
    let scale = (size as f32) / 16.0;
    let margin_x = (1.0 * scale).max(1.0).round() * (SUPERSAMPLE_SCALE as f32);
    let bottom_pad = (1.0 * scale).max(1.0).round() * (SUPERSAMPLE_SCALE as f32);
    // Slender ~1.6 logical px pill height (matches taskbar widget's minimalist micro bar).
    let bar_h = (1.6 * scale * (SUPERSAMPLE_SCALE as f32)).max(6.0);
    let y1 = hi - bottom_pad;
    let y0 = (y1 - bar_h).max(0.0);
    (margin_x, (hi - margin_x).max(margin_x + 4.0), y0, y1)
}

/// Height in physical pixels reserved at the bottom for the micro progress bar + bottom margin.
#[inline]
fn bar_reserved_px(size: usize, has_percent: bool) -> usize {
    if !has_percent {
        return 0;
    }
    let (_, _, y0_hi, _) = micro_bar_bounds_hi(size);
    let bar_top_px = (y0_hi / (SUPERSAMPLE_SCALE as f32)).floor() as usize;
    size.saturating_sub(bar_top_px)
}

/// Top multi-device strip bounds in 4x subpixels (used at `< 24px` where micro-text would blur).
fn top_strip_bounds_hi(size: usize) -> (f32, f32, f32, f32) {
    let hi = (size * SUPERSAMPLE_SCALE) as f32;
    let scale = (size as f32) / 16.0;
    let margin_x = (1.5 * scale).max(1.0).round() * (SUPERSAMPLE_SCALE as f32);
    let top_pad = if size >= 20 {
        (SUPERSAMPLE_SCALE as f32) * 0.5
    } else {
        0.0
    };
    let strip_h = (1.5 * scale * (SUPERSAMPLE_SCALE as f32)).clamp(5.5, 9.0);
    (
        margin_x,
        (hi - margin_x).max(margin_x + 4.0),
        top_pad,
        top_pad + strip_h,
    )
}

/// Height in physical pixels reserved at the top for the multi-device badge (strip or 2-char tag).
#[inline]
fn top_badge_reserved_px(size: usize, has_badge: bool) -> usize {
    if !has_badge {
        return 0;
    }
    if size >= 24 {
        // Reserve top band for crisp 2-char uppercase tag (e.g. 6px @ 24px, 8px @ 32px).
        ((size as f32) * 0.27).round().clamp(6.0, 14.0) as usize
    } else {
        let (_, _, _, y1_hi) = top_strip_bounds_hi(size);
        let strip_bot = (y1_hi / (SUPERSAMPLE_SCALE as f32)).ceil() as usize;
        strip_bot + 1
    }
}

/// Signed distance to a horizontal full-pill capsule `[x0..x1] x [y0..y1]` in 4x subpixel coordinates.
#[inline]
fn pill_sdf(px: f32, py: f32, x0: f32, x1: f32, y0: f32, y1: f32) -> f32 {
    let r = (y1 - y0) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let cx0 = (x0 + r).min((x0 + x1) * 0.5);
    let cx1 = (x1 - r).max((x0 + x1) * 0.5);
    let clamped_x = px.clamp(cx0, cx1);
    let dx = px - clamped_x;
    let dy = py - cy;
    (dx * dx + dy * dy).sqrt() - r
}

/// Composes final premultiplied BGRA pixel buffer (`size x size x 4`) from pure text coverage
/// alpha (`0..255`), optional multi-device top badge (distinct color strip at <24px or crisp 2-char
/// tag at >=24px), plus a slender Fluent accent micro progress bar along the bottom edge.
#[cfg(test)]
pub fn compose_tray_bgra(
    size: usize,
    text_alpha: &[u8],
    state: IconVisualState,
    light_taskbar: bool,
) -> Vec<u32> {
    compose_tray_bgra_with_badge(size, text_alpha, state, light_taskbar, None)
}

fn compose_tray_bgra_with_badge(
    size: usize,
    text_alpha: &[u8],
    state: IconVisualState,
    light_taskbar: bool,
    badge: Option<TrayDeviceBadge>,
) -> Vec<u32> {
    let mut pixels = vec![0u32; size * size];
    if text_alpha.len() < size * size || size == 0 {
        return pixels;
    }

    let (text_rgb, bar_rgb) = select_icon_colors(state, light_taskbar);
    for (dst, &alpha) in pixels.iter_mut().zip(text_alpha.iter()) {
        if alpha > 0 {
            *dst = premul_bgra_u32(text_rgb, alpha);
        }
    }

    if let Some(b) = badge {
        if size >= 24 {
            let tag_str: String = b.tag.iter().filter(|&&c| c != ' ').collect();
            let top_zone = top_badge_reserved_px(size, true);
            let tag_hi = rasterize_top_tag_4x_alpha(size, &tag_str, top_zone);
            let tag_lo =
                downsample_4x_box(&tag_hi, size * SUPERSAMPLE_SCALE, size * SUPERSAMPLE_SCALE);
            let tag_opacity: u32 = if state.sleeping { 185 } else { 255 };
            for (dst, &a_raw) in pixels.iter_mut().zip(tag_lo.iter()) {
                if a_raw > 0 {
                    let a = ((u32::from(a_raw) * tag_opacity + 127) / 255) as u8;
                    if a > 0 {
                        *dst = blend_premul_over(*dst, premul_bgra_u32(b.accent, a));
                    }
                }
            }
        } else {
            let (sx0_hi, sx1_hi, sy0_hi, sy1_hi) = top_strip_bounds_hi(size);
            let y_end = ((sy1_hi / (SUPERSAMPLE_SCALE as f32)).ceil() as usize).min(size);
            let max_a: u32 = if state.sleeping { 175 } else { 255 };
            for dy in 0..y_end {
                for dx in 0..size {
                    let mut cov = 0u32;
                    let sx0 = (dx * SUPERSAMPLE_SCALE) as f32;
                    let sy0 = (dy * SUPERSAMPLE_SCALE) as f32;
                    for oy in 0..SUPERSAMPLE_SCALE {
                        let py = sy0 + (oy as f32) + 0.5;
                        for ox in 0..SUPERSAMPLE_SCALE {
                            let px = sx0 + (ox as f32) + 0.5;
                            if pill_sdf(px, py, sx0_hi, sx1_hi, sy0_hi, sy1_hi) <= 0.0 {
                                cov += 1;
                            }
                        }
                    }
                    if cov > 0 {
                        let a = ((cov * max_a + 8) / 16).min(255) as u8;
                        if a > 0 {
                            let idx = dy * size + dx;
                            pixels[idx] =
                                blend_premul_over(pixels[idx], premul_bgra_u32(b.accent, a));
                        }
                    }
                }
            }
        }
    }

    if let (Some(pct), Some(bar_c)) = (state.percent, bar_rgb) {
        let pct = pct.min(100);
        let (bx0, bx1, by0, by1) = micro_bar_bounds_hi(size);
        let track_rgb = if light_taskbar {
            Rgb::new(0x00, 0x00, 0x00)
        } else {
            Rgb::new(0xFF, 0xFF, 0xFF)
        };
        let track_max_a: u32 = if light_taskbar { 28 } else { 32 };
        let fill_max_a: u32 = if state.sleeping { 150 } else { 255 };

        let bar_w = (bx1 - bx0).max(1.0);
        let fill_x1 = if pct == 0 {
            bx0
        } else {
            let min_pill = (by1 - by0).min(bar_w);
            bx0 + (bar_w * f32::from(pct) / 100.0).max(min_pill)
        };

        let y_start = ((by0 / (SUPERSAMPLE_SCALE as f32)).floor() as usize).min(size);
        let y_end = ((by1 / (SUPERSAMPLE_SCALE as f32)).ceil() as usize).min(size);

        for dy in y_start..y_end {
            for dx in 0..size {
                let mut track_cov = 0u32;
                let mut fill_cov = 0u32;
                let sx0 = (dx * SUPERSAMPLE_SCALE) as f32;
                let sy0 = (dy * SUPERSAMPLE_SCALE) as f32;
                for oy in 0..SUPERSAMPLE_SCALE {
                    let py = sy0 + (oy as f32) + 0.5;
                    for ox in 0..SUPERSAMPLE_SCALE {
                        let px = sx0 + (ox as f32) + 0.5;
                        if pill_sdf(px, py, bx0, bx1, by0, by1) <= 0.0 {
                            track_cov += 1;
                            if pct > 0 && pill_sdf(px, py, bx0, fill_x1, by0, by1) <= 0.0 {
                                fill_cov += 1;
                            }
                        }
                    }
                }
                if track_cov == 0 {
                    continue;
                }
                let idx = dy * size + dx;
                let track_a = ((track_cov * track_max_a + 8) / 16).min(255) as u8;
                if track_a > 0 {
                    pixels[idx] =
                        blend_premul_over(pixels[idx], premul_bgra_u32(track_rgb, track_a));
                }
                if fill_cov > 0 {
                    let fill_a = ((fill_cov * fill_max_a + 8) / 16).min(255) as u8;
                    if fill_a > 0 {
                        pixels[idx] =
                            blend_premul_over(pixels[idx], premul_bgra_u32(bar_c, fill_a));
                    }
                }
            }
        }
    }

    pixels
}

/// Enables Per-Monitor DPI Awareness v2 for crisp dynamic icon scaling.
pub fn enable_per_monitor_dpi_v2() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Queries the current taskbar DPI and returns the exact `SM_CXSMICON` pixel size (clamped 16..=64).
pub fn query_tray_icon_size() -> i32 {
    unsafe {
        let tray_hwnd = FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or(HWND::default());
        let dpi = if !tray_hwnd.0.is_null() {
            let d = GetDpiForWindow(tray_hwnd);
            if d > 0 { d } else { GetDpiForSystem() }
        } else {
            GetDpiForSystem()
        };
        let dpi = if dpi == 0 { 96 } else { dpi };
        GetSystemMetricsForDpi(SM_CXSMICON, dpi).clamp(16, 64)
    }
}

/// Reads Windows `SystemUsesLightTheme` from HKCU to adapt normal digit color to light/dark taskbar.
pub fn is_taskbar_light_theme() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut val: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegGetValueW(
            hkey,
            None,
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && val != 0
    }
}

#[inline]
fn set_px_4x(hi: &mut [u8], hi_w: usize, px_x: usize, px_y: usize, alpha: u8) {
    let sx0 = px_x * SUPERSAMPLE_SCALE;
    let sy0 = px_y * SUPERSAMPLE_SCALE;
    for oy in 0..SUPERSAMPLE_SCALE {
        let row = (sy0 + oy) * hi_w + sx0;
        for ox in 0..SUPERSAMPLE_SCALE {
            let cur = hi[row + ox];
            if alpha > cur {
                hi[row + ox] = alpha;
            }
        }
    }
}

/// Draws a crisp pixel-aligned `'1'` inside `one_w x h` at `(x0, y0)` into a 4x alpha buffer,
/// keeping outer boundaries strictly inside `[x0 .. x0 + one_w)` so inter-digit gaps stay 100% clear.
#[allow(clippy::too_many_arguments)]
fn draw_crisp_one_4x(
    hi: &mut [u8],
    hi_w: usize,
    x0: usize,
    y0: usize,
    one_w: usize,
    h: usize,
    solid: usize,
    inner_aa: u8,
) {
    let stem_right = x0 + one_w;
    let stem_left = stem_right.saturating_sub(solid);
    for y in 0..h {
        for x in stem_left..stem_right {
            set_px_4x(hi, hi_w, x, y0 + y, 255);
        }
        if inner_aa > 0 && stem_left > x0 {
            set_px_4x(hi, hi_w, stem_left - 1, y0 + y, inner_aa);
        }
    }
    // Modern Segoe UI top-left serif flag (no heavy bottom crossbar)
    if stem_left > x0 && h >= 5 {
        let flag_x = x0;
        set_px_4x(hi, hi_w, flag_x, y0 + 1, 200);
        if solid >= 2 && h >= 12 {
            set_px_4x(hi, hi_w, flag_x, y0 + 2, 160);
            if flag_x + 1 < stem_left {
                set_px_4x(hi, hi_w, flag_x + 1, y0 + 1, 235);
            }
        } else if flag_x + 1 < stem_left {
            set_px_4x(hi, hi_w, flag_x + 1, y0, 120);
            set_px_4x(hi, hi_w, flag_x + 1, y0 + 1, 240);
        }
    }
}

/// Draws a crisp pixel-aligned rounded `'0'` inside `w x h` at `(x0, y0)` into a 4x alpha buffer,
/// with fractional weight applied strictly inward so adjacent transparent gap columns stay `0`.
#[allow(clippy::too_many_arguments)]
fn draw_crisp_zero_4x(
    hi: &mut [u8],
    hi_w: usize,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    solid: usize,
    inner_aa: u8,
) {
    // Top & bottom horizontal bars (trimmed 1px at outer corners for clean rounded oval ends)
    for dy in 0..solid {
        for dx in 1..(w.saturating_sub(1)) {
            set_px_4x(hi, hi_w, x0 + dx, y0 + dy, 255);
            set_px_4x(hi, hi_w, x0 + dx, y0 + h - 1 - dy, 255);
        }
    }
    if inner_aa > 0 && solid * 2 + 2 < h {
        for dx in 1..(w.saturating_sub(1)) {
            set_px_4x(hi, hi_w, x0 + dx, y0 + solid, inner_aa);
            set_px_4x(hi, hi_w, x0 + dx, y0 + h - 1 - solid, inner_aa);
        }
    }

    // Left & right vertical walls (trimmed 1px at top/bottom corners)
    for dy in 1..(h.saturating_sub(1)) {
        for dx in 0..solid {
            set_px_4x(hi, hi_w, x0 + dx, y0 + dy, 255);
            set_px_4x(hi, hi_w, x0 + w - 1 - dx, y0 + dy, 255);
        }
        if inner_aa > 0 && solid * 2 + 2 < w {
            set_px_4x(hi, hi_w, x0 + solid, y0 + dy, inner_aa);
            set_px_4x(hi, hi_w, x0 + w - 1 - solid, y0 + dy, inner_aa);
        }
    }

    // Subtle inner-corner smoothing for larger icons (w >= 6) without touching outer gap pixels
    if w >= 6 && h >= 11 && solid < w / 2 {
        let c_a = inner_aa.max(90);
        set_px_4x(hi, hi_w, x0 + solid, y0 + solid, c_a);
        set_px_4x(hi, hi_w, x0 + w - 1 - solid, y0 + solid, c_a);
        set_px_4x(hi, hi_w, x0 + solid, y0 + h - 1 - solid, c_a);
        set_px_4x(hi, hi_w, x0 + w - 1 - solid, y0 + h - 1 - solid, c_a);
    }
}

/// Renders `"100"` using crisp pixel-aligned compact digits with guaranteed `>= 1` physical pixel
/// transparent spacing between `'1'`, `'0'`, `'0'` and balanced breathing margins on all sides.
fn rasterize_crisp_100_4x(size: usize, zone_y0_px: usize, zone_h_px: usize) -> Vec<u8> {
    let hi_w = size * SUPERSAMPLE_SCALE;
    let mut dst = vec![0u8; hi_w * hi_w];
    if size < 16 || zone_h_px < 7 {
        return dst;
    }

    let max_h = if zone_h_px >= 11 {
        zone_h_px.saturating_sub(2).max(9)
    } else {
        zone_h_px
    };
    let digit_h = (((size as f32) * 0.56).round() as usize).clamp(7, max_h);
    let zero_w = (((size as f32) * 0.25).round() as usize).clamp(4, 16);
    let one_w = if size < 20 {
        2
    } else if size < 28 {
        3
    } else {
        (size / 8).max(3)
    };
    let gap = if size >= 24 { (size / 12).max(2) } else { 1 };

    let total_w = one_w + gap + zero_w + gap + zero_w;
    let x0 = size.saturating_sub(total_w) / 2;
    let y0 = zone_y0_px + zone_h_px.saturating_sub(digit_h) / 2;

    let stroke_f = ((size as f32) / 16.0).clamp(1.0, 4.0);
    let solid = (stroke_f.floor() as usize).max(1);
    let frac = stroke_f - (solid as f32);
    let inner_aa = (frac * 255.0).round().clamp(0.0, 220.0) as u8;

    draw_crisp_one_4x(&mut dst, hi_w, x0, y0, one_w, digit_h, solid, inner_aa);
    let z1_x = x0 + one_w + gap;
    draw_crisp_zero_4x(&mut dst, hi_w, z1_x, y0, zero_w, digit_h, solid, inner_aa);
    let z2_x = z1_x + zero_w + gap;
    draw_crisp_zero_4x(&mut dst, hi_w, z2_x, y0, zero_w, digit_h, solid, inner_aa);

    dst
}

/// Rasterizes a miniature 2-char uppercase device tag (e.g. `T2`, `BX`, `V8`) at 4x resolution
/// centered inside the top `top_zone_px` band of a `>= 24px` multi-device tray icon.
fn rasterize_top_tag_4x_alpha(size: usize, tag: &str, top_zone_px: usize) -> Vec<u8> {
    let hi = size * SUPERSAMPLE_SCALE;
    let mut dst = vec![0u8; hi * hi];
    if size < 24 || top_zone_px < 5 || tag.is_empty() {
        return dst;
    }
    let mut wide: Vec<u16> = tag.encode_utf16().collect();
    let zone_hi = top_zone_px * SUPERSAMPLE_SCALE;
    let target_max_w = hi.saturating_sub(2 * SUPERSAMPLE_SCALE).max(8);
    let target_max_h = zone_hi.saturating_sub(4).max(8);
    let sw = hi * 2;
    let sh = hi * 2;

    unsafe {
        let dc = OwnedDc(CreateCompatibleDC(None));
        if dc.0.0.is_null() {
            return dst;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sw as i32,
                biHeight: -(sh as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return dst;
        };
        let _bmp_guard = OwnedGdiObj(HGDIOBJ(bmp.0));
        let old_bmp = SelectObject(dc.0, HGDIOBJ(bmp.0));
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, sw * sh);

        let mut font_h = ((target_max_h as f32) * 1.45).round() as i32;
        let mut luma = vec![0u8; sw * sh];
        let mut final_bounds = None;

        for _ in 0..4 {
            px.fill(0);
            let font = CreateFontW(
                -font_h.max(8),
                0,
                0,
                0,
                700, // SemiBold/Bold keeps tiny 6-8px 2-char tag high contrast
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Segoe UI Variable Text"),
            );
            let _font_guard = OwnedGdiObj(HGDIOBJ(font.0));
            let old_font = SelectObject(dc.0, HGDIOBJ(font.0));
            SetBkMode(dc.0, TRANSPARENT);
            SetTextColor(dc.0, COLORREF(0x00FF_FFFF));
            let mut rc = RECT {
                left: (hi / 4) as i32,
                top: (hi / 4) as i32,
                right: sw as i32,
                bottom: sh as i32,
            };
            DrawTextW(
                dc.0,
                &mut wide,
                &mut rc,
                DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP | DT_NOPREFIX,
            );
            let _ = GdiFlush();
            SelectObject(dc.0, old_font);

            for (dst_a, &rgb) in luma.iter_mut().zip(px.iter()) {
                let r = ((rgb >> 16) & 0xFF) as u8;
                let g = ((rgb >> 8) & 0xFF) as u8;
                let b = (rgb & 0xFF) as u8;
                *dst_a = r.max(g).max(b);
            }
            let Some(bounds) = find_ink_bounds(&luma, sw, sh) else {
                break;
            };
            let ink_w = bounds.2 - bounds.0 + 1;
            let ink_h = bounds.3 - bounds.1 + 1;
            final_bounds = Some(bounds);
            if ink_w <= target_max_w && ink_h <= target_max_h {
                break;
            }
            let sx = if ink_w > target_max_w {
                (target_max_w as f32) / (ink_w as f32)
            } else {
                1.0
            };
            let sy = if ink_h > target_max_h {
                (target_max_h as f32) / (ink_h as f32)
            } else {
                1.0
            };
            font_h = ((font_h as f32) * sx.min(sy) * 0.94).floor().max(8.0) as i32;
        }

        SelectObject(dc.0, old_bmp);

        if let Some((min_x, min_y, max_x, max_y)) = final_bounds {
            let ink_w = (max_x - min_x + 1).min(hi);
            let ink_h = (max_y - min_y + 1).min(zone_hi);
            let dst_x0 = (hi - ink_w) / 2;
            let dst_y0 = (zone_hi - ink_h) / 2;
            for y in 0..ink_h {
                let src_row = (min_y + y) * sw + min_x;
                let dst_row = (dst_y0 + y) * hi + dst_x0;
                dst[dst_row..dst_row + ink_w].copy_from_slice(&luma[src_row..src_row + ink_w]);
            }
        }
    }
    dst
}

/// Renders the text at 4x resolution onto an oversized scratch DIB (or pixel-aligned compact
/// digits for `"100"`), optically crops and centers the ink inside the text zone above the
/// slender bottom micro progress bar, and returns the `4*size x 4*size` grayscale coverage buffer.
#[cfg(test)]
pub fn rasterize_text_4x_alpha(size: usize, state: IconVisualState) -> Vec<u8> {
    rasterize_text_4x_alpha_in_zone(size, state, false)
}

fn rasterize_text_4x_alpha_in_zone(
    size: usize,
    state: IconVisualState,
    has_top_badge: bool,
) -> Vec<u8> {
    let hi = size * SUPERSAMPLE_SCALE;
    let mut dst = vec![0u8; hi * hi];
    if size == 0 {
        return dst;
    }

    let label = format_icon_label(state.percent);
    let top_px = top_badge_reserved_px(size, has_top_badge);
    let bar_px = bar_reserved_px(size, state.percent.is_some());
    let gap_px = if bar_px > 0 {
        if has_top_badge && size < 24 {
            1
        } else {
            (size / 12).max(1)
        }
    } else {
        0
    };
    let text_zone_px = size.saturating_sub(top_px + bar_px + gap_px).max(7);

    // For `"100"`, use pixel-aligned compact digits so `1`, `0`, `0` always maintain >= 1 physical
    // pixel of clean transparent separation with zero downsampling blur or adhesion.
    if label.len() >= 3 {
        return rasterize_crisp_100_4x(size, top_px, text_zone_px);
    }

    let mut wide: Vec<u16> = label.encode_utf16().collect();
    let top_hi = top_px * SUPERSAMPLE_SCALE;
    let text_zone_hi = text_zone_px * SUPERSAMPLE_SCALE;
    let margin_x_px = (size / 12).max(1);
    let target_max_w = hi
        .saturating_sub(margin_x_px * 2 * SUPERSAMPLE_SCALE)
        .max(8);
    // Target ~9.5 logical px ink height (58% of icon size) for generous breathing margins.
    let height_ratio = if has_top_badge { 0.48 } else { 0.58 };
    let desired_ink_h = (((size as f32) * height_ratio * (SUPERSAMPLE_SCALE as f32)).round()
        as usize)
        .min(text_zone_hi.saturating_sub(4).max(4));
    let target_max_h = desired_ink_h.max(4);

    // Oversized scratch buffer (2*hi x 2*hi) prevents any GDI overhang clipping before ink-crop.
    let sw = hi * 2;
    let sh = hi * 2;

    unsafe {
        let dc = OwnedDc(CreateCompatibleDC(None));
        if dc.0.0.is_null() {
            return dst;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: sw as i32,
                biHeight: -(sh as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return dst;
        };
        let _bmp_guard = OwnedGdiObj(HGDIOBJ(bmp.0));
        let old_bmp = SelectObject(dc.0, HGDIOBJ(bmp.0));
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, sw * sh);

        let mut font_h = ((target_max_h as f32) * 1.40).round() as i32;
        let mut luma = vec![0u8; sw * sh];
        let mut final_bounds = None;

        for _attempt in 0..5 {
            px.fill(0);
            let font = CreateFontW(
                -font_h.max(8),
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Segoe UI Variable Text"),
            );
            let _font_guard = OwnedGdiObj(HGDIOBJ(font.0));
            let old_font = SelectObject(dc.0, HGDIOBJ(font.0));
            SetBkMode(dc.0, TRANSPARENT);
            SetTextColor(dc.0, COLORREF(0x00FF_FFFF));

            let mut rc = RECT {
                left: (hi / 4) as i32,
                top: (hi / 4) as i32,
                right: sw as i32,
                bottom: sh as i32,
            };
            DrawTextW(
                dc.0,
                &mut wide,
                &mut rc,
                DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP | DT_NOPREFIX,
            );
            let _ = GdiFlush();
            SelectObject(dc.0, old_font);

            for (dst_a, &rgb) in luma.iter_mut().zip(px.iter()) {
                let r = ((rgb >> 16) & 0xFF) as u8;
                let g = ((rgb >> 8) & 0xFF) as u8;
                let b = (rgb & 0xFF) as u8;
                *dst_a = r.max(g).max(b);
            }

            let Some(bounds) = find_ink_bounds(&luma, sw, sh) else {
                break;
            };
            let ink_w = bounds.2 - bounds.0 + 1;
            let ink_h = bounds.3 - bounds.1 + 1;
            final_bounds = Some(bounds);

            if ink_w <= target_max_w && ink_h <= target_max_h {
                break;
            }
            let sx = if ink_w > target_max_w {
                (target_max_w as f32) / (ink_w as f32)
            } else {
                1.0
            };
            let sy = if ink_h > target_max_h {
                (target_max_h as f32) / (ink_h as f32)
            } else {
                1.0
            };
            let scale = sx.min(sy) * 0.96;
            font_h = ((font_h as f32) * scale).floor().max(8.0) as i32;
        }

        SelectObject(dc.0, old_bmp);

        if let Some((min_x, min_y, max_x, max_y)) = final_bounds {
            let ink_w = (max_x - min_x + 1).min(hi);
            let ink_h = (max_y - min_y + 1).min(text_zone_hi);
            let dst_x0 = (hi - ink_w) / 2;
            let dst_y0 = top_hi + (text_zone_hi - ink_h) / 2;
            for y in 0..ink_h {
                let src_row = (min_y + y) * sw + min_x;
                let dst_row = (dst_y0 + y) * hi + dst_x0;
                dst[dst_row..dst_row + ink_w].copy_from_slice(&luma[src_row..src_row + ink_w]);
            }
        }
    }

    dst
}

/// Diagnostic snapshot + owned `HICON` returned by `render_tray_icon_checked()`.
#[derive(Clone, Copy, Debug)]
pub struct IconRenderResult {
    pub hicon: Option<HICON>,
    pub size: i32,
    pub light_taskbar: bool,
    pub nonzero_alpha_pixels: usize,
    pub total_pixels: usize,
    pub used_fallback_app_icon: bool,
}

fn load_fallback_app_icon() -> Option<HICON> {
    unsafe {
        let shared = LoadIconW(None, IDI_APPLICATION).ok()?;
        // CopyIcon returns an independent HICON safe to pass to DestroyIcon().
        CopyIcon(shared).ok()
    }
}

/// Renders a complete 4x-supersampled Win32 `HICON` with explicit monochrome AND-mask,
/// `GdiFlush()` synchronization, non-zero pixel check, and `LoadIconW(IDI_APPLICATION)` fallback.
/// Caller owns `result.hicon` and MUST destroy it via `DestroyIcon` after replacing/exiting.
#[cfg(test)]
pub fn render_tray_icon_checked(
    size: i32,
    state: IconVisualState,
    light_taskbar: bool,
) -> IconRenderResult {
    render_tray_icon_with_badge(size, state, light_taskbar, None)
}

/// Renders a 4x-supersampled Win32 `HICON`, optionally adding a top multi-device identification
/// cue (`badge = Some(...)` when 2+ mice share Tray Icon Only mode).
pub fn render_tray_icon_with_badge(
    size: i32,
    state: IconVisualState,
    light_taskbar: bool,
    badge: Option<TrayDeviceBadge>,
) -> IconRenderResult {
    let size_u = size.clamp(16, 64) as usize;
    let size_i = size_u as i32;
    let total_pixels = size_u * size_u;

    let hi_alpha = rasterize_text_4x_alpha_in_zone(size_u, state, badge.is_some());
    let lo_alpha = downsample_4x_box(
        &hi_alpha,
        size_u * SUPERSAMPLE_SCALE,
        size_u * SUPERSAMPLE_SCALE,
    );
    let bgra = compose_tray_bgra_with_badge(size_u, &lo_alpha, state, light_taskbar, badge);
    let nonzero_alpha_pixels = bgra.iter().filter(|&&p| (p >> 24) > 0).count();

    let custom_icon = if nonzero_alpha_pixels > 0 {
        create_icon_from_bgra(size_u, size_i, &bgra)
    } else {
        None
    };

    if let Some(hicon) = custom_icon {
        return IconRenderResult {
            hicon: Some(hicon),
            size: size_i,
            light_taskbar,
            nonzero_alpha_pixels,
            total_pixels,
            used_fallback_app_icon: false,
        };
    }

    IconRenderResult {
        hicon: load_fallback_app_icon(),
        size: size_i,
        light_taskbar,
        nonzero_alpha_pixels,
        total_pixels,
        used_fallback_app_icon: true,
    }
}

fn create_icon_from_bgra(size_u: usize, size_i: i32, bgra: &[u32]) -> Option<HICON> {
    unsafe {
        let dc = OwnedDc(CreateCompatibleDC(None));
        if dc.0.0.is_null() {
            return None;
        }
        // Use BITMAPV5HEADER with explicit BGRA bitfield masks so Win11 DWM & Shell_NotifyIconW
        // treat the 32-bit surface strictly as alpha-blended BGRA with zero halo artifacts.
        let bmi_v5 = BITMAPV5HEADER {
            bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: size_i,
            bV5Height: -size_i, // top-down
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5RedMask: 0x00FF_0000,
            bV5GreenMask: 0x0000_FF00,
            bV5BlueMask: 0x0000_00FF,
            bV5AlphaMask: 0xFF00_0000,
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(color_bmp) = CreateDIBSection(
            Some(dc.0),
            (&bmi_v5 as *const BITMAPV5HEADER).cast::<BITMAPINFO>(),
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) else {
            return None;
        };
        let _color_guard = OwnedGdiObj(HGDIOBJ(color_bmp.0));
        if bits.is_null() {
            return None;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u32, size_u * size_u);
        dst.copy_from_slice(bgra);
        let _ = GdiFlush();

        // Accurate WORD-aligned 1-bit monochrome AND mask: bit=1 where alpha==0 (transparent),
        // bit=0 where alpha>0 (alpha-blended), ensuring clean transparency across all Win32 paths.
        let mask_stride = size_u.div_ceil(16) * 2;
        let mut mask_bits = vec![0u8; mask_stride * size_u];
        for y in 0..size_u {
            for x in 0..size_u {
                if (bgra[y * size_u + x] >> 24) == 0 {
                    mask_bits[y * mask_stride + (x / 8)] |= 0x80u8 >> (x & 7);
                }
            }
        }
        let mask_bmp: HBITMAP = CreateBitmap(size_i, size_i, 1, 1, Some(mask_bits.as_ptr().cast()));
        if mask_bmp.0.is_null() {
            return None;
        }
        let _mask_guard = OwnedGdiObj(HGDIOBJ(mask_bmp.0));

        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let hicon = CreateIconIndirect(&info).ok()?;
        if hicon.0.is_null() { None } else { Some(hicon) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;

    #[test]
    fn formats_icon_labels_compactly() {
        assert_eq!(format_icon_label(Some(100)), "100");
        assert_eq!(format_icon_label(Some(75)), "75");
        assert_eq!(format_icon_label(Some(5)), "5");
        assert_eq!(format_icon_label(Some(0)), "0");
        assert_eq!(format_icon_label(None), "--");
    }

    #[test]
    fn selects_distinct_colors_for_normal_low_charging_and_theme() {
        let normal_dark = select_icon_colors(
            IconVisualState {
                percent: Some(75),
                charging: false,
                sleeping: false,
            },
            false,
        );
        let normal_light = select_icon_colors(
            IconVisualState {
                percent: Some(75),
                charging: false,
                sleeping: false,
            },
            true,
        );
        assert!(normal_dark.0.r > 240 && normal_dark.0.g > 240 && normal_dark.0.b > 240);
        assert!(normal_light.0.r < 40 && normal_light.0.g < 40 && normal_light.0.b < 40);
        assert_eq!(normal_light.1, Some(Rgb::new(0x00, 0x67, 0xC0)));
        assert_eq!(normal_dark.1, Some(Rgb::new(0x4C, 0xC2, 0xFF)));

        let low = select_icon_colors(
            IconVisualState {
                percent: Some(20),
                charging: false,
                sleeping: false,
            },
            false,
        );
        assert!(low.0.r > 200 && low.0.g < 100 && low.0.b < 100);

        let charging = select_icon_colors(
            IconVisualState {
                percent: Some(15),
                charging: true,
                sleeping: false,
            },
            false,
        );
        assert!(charging.0.g > 180 && charging.0.r < 120);

        let offline = select_icon_colors(
            IconVisualState {
                percent: None,
                charging: false,
                sleeping: false,
            },
            false,
        );
        assert!(offline.1.is_none());
    }

    #[test]
    fn box_filter_4x_and_ink_bounds_are_exact() {
        // 8x8 -> 2x2 downsampling
        let mut hi = vec![0u8; 8 * 8];
        // Top-left 4x4 block: all 255 -> 255
        for y in 0..4 {
            for x in 0..4 {
                hi[y * 8 + x] = 255;
            }
        }
        // Top-right 4x4 block: 8 of 16 pixels = 255 -> round(8*255/16) = 128
        for y in 0..2 {
            for x in 4..8 {
                hi[y * 8 + x] = 255;
            }
        }
        // Bottom-left 4x4 block: 1 of 16 pixels = 255 -> round(255/16) = 16
        hi[4 * 8] = 255;

        let lo = downsample_4x_box(&hi, 8, 8);
        assert_eq!(lo, vec![255, 128, 16, 0]);

        assert_eq!(find_ink_bounds(&hi, 8, 8), Some((0, 0, 7, 4)));
        assert_eq!(find_ink_bounds(&[0u8; 16], 4, 4), None);
    }

    #[test]
    fn renders_unclipped_100_and_all_dpi_icons_cleanly() {
        // 100 at 16px (64x64 @ 4x) must contain ink and stay cleanly within horizontal bounds
        let hi_100 = rasterize_text_4x_alpha(
            16,
            IconVisualState {
                percent: Some(100),
                charging: false,
                sleeping: false,
            },
        );
        assert_eq!(hi_100.len(), 64 * 64);
        let bounds = find_ink_bounds(&hi_100, 64, 64).expect("100 must render visible ink");
        assert!(
            bounds.2 - bounds.0 >= 40,
            "100 should fill width clearly, got {:?}",
            bounds
        );
        assert!(
            bounds.3 < 64 - 12,
            "100 must leave space for bottom status bar, got {:?}",
            bounds
        );

        // Smoke test real Win32 HICON creation + immediate destruction across DPI sizes
        for &size in &[16, 20, 24, 32] {
            for state in [
                IconVisualState {
                    percent: Some(100),
                    charging: false,
                    sleeping: false,
                },
                IconVisualState {
                    percent: Some(75),
                    charging: false,
                    sleeping: false,
                },
                IconVisualState {
                    percent: Some(18),
                    charging: false,
                    sleeping: false,
                },
                IconVisualState {
                    percent: Some(88),
                    charging: true,
                    sleeping: false,
                },
                IconVisualState {
                    percent: None,
                    charging: false,
                    sleeping: false,
                },
            ] {
                let res = render_tray_icon_checked(size, state, false);
                assert!(
                    !res.used_fallback_app_icon,
                    "custom icon should render cleanly"
                );
                assert!(
                    res.nonzero_alpha_pixels > 0,
                    "icon must not be completely transparent (size={size}, state={state:?})"
                );
                let hicon = res.hicon.expect("render_tray_icon_checked must succeed");
                assert!(!hicon.0.is_null());
                let mut info = ICONINFO::default();
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetIconInfo(hicon, &mut info)
                        .expect("GetIconInfo must succeed");
                    assert!(info.fIcon.as_bool());
                    assert!(!info.hbmColor.0.is_null());
                    assert!(!info.hbmMask.0.is_null());
                    let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
                    let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
                    let _ = DestroyIcon(hicon);
                }
            }
        }
    }

    #[test]
    fn premul_bgra_has_zero_white_halo_and_fluent_micro_bar() {
        let state = IconVisualState {
            percent: Some(75),
            charging: false,
            sleeping: false,
        };
        let hi = rasterize_text_4x_alpha(20, state);
        let lo = downsample_4x_box(&hi, 80, 80);
        let bgra = compose_tray_bgra(20, &lo, state, true);

        // Text region (above micro bar): every pixel must strictly match premultiplied `#1F1F1F`,
        // with zero white-matte bleed and strictly `0x0000_0000` where alpha == 0.
        let bar_top = 20 - bar_reserved_px(20, true);
        for y in 0..bar_top {
            for x in 0..20 {
                let p = bgra[y * 20 + x];
                let a = (p >> 24) & 0xFF;
                let r = (p >> 16) & 0xFF;
                let g = (p >> 8) & 0xFF;
                let b = p & 0xFF;
                if a == 0 {
                    assert_eq!(p, 0, "transparent pixel must be zeroed");
                } else {
                    let expected = (0x1Fu32 * a + 127) / 255;
                    assert_eq!(
                        (r, g, b),
                        (expected, expected, expected),
                        "text edge must be pure premultiplied #1F1F1F without white halo"
                    );
                }
            }
        }

        // Bottom micro progress bar must contain Fluent Microsoft blue (`#0067C0`: b > g > r)
        let blue_bar_px = bgra[bar_top * 20..]
            .iter()
            .filter(|&&p| {
                let a = (p >> 24) & 0xFF;
                let r = (p >> 16) & 0xFF;
                let g = (p >> 8) & 0xFF;
                let b = p & 0xFF;
                a >= 120 && b > g && g > r
            })
            .count();
        assert!(
            blue_bar_px >= 8,
            "expected Fluent blue bottom micro bar pixels, got {blue_bar_px}"
        );
    }

    #[test]
    fn crisp_100_has_clean_transparent_gaps_and_margins_at_all_dpis() {
        let state = IconVisualState {
            percent: Some(100),
            charging: false,
            sleeping: false,
        };
        for &size in &[16usize, 20, 24, 32] {
            let hi = rasterize_text_4x_alpha(size, state);
            let lo = downsample_4x_box(&hi, size * SUPERSAMPLE_SCALE, size * SUPERSAMPLE_SCALE);
            let bar_top = size - bar_reserved_px(size, true);
            let bounds = find_ink_bounds(&lo, size, bar_top).expect("100 must have visible ink");

            // Balanced horizontal & top breathing margins
            assert!(
                bounds.0 >= 1 && bounds.2 <= size - 2,
                "100 lacks horizontal margin at {size}px: bounds={bounds:?}"
            );
            assert!(
                bounds.1 >= 1,
                "100 lacks top margin at {size}px: bounds={bounds:?}"
            );

            // Count distinct non-empty vertical column segments across the text zone:
            // must be exactly 3 (`1`, `0`, `0`), proving >= 1 full transparent pixel column gap!
            let mut segments = 0usize;
            let mut in_seg = false;
            for x in 0..size {
                let col_has_ink = (0..bar_top).any(|y| lo[y * size + x] > 0);
                if col_has_ink && !in_seg {
                    segments += 1;
                    in_seg = true;
                } else if !col_has_ink {
                    in_seg = false;
                }
            }
            assert_eq!(
                segments, 3,
                "100 at {size}px must have 3 cleanly separated digits (1, 0, 0), got {segments} segments"
            );
        }

        // Also verify 100 WITH multi-device top badge maintains 3 cleanly separated digits & zero halo!
        let badge = TrayDeviceBadge {
            tag: ['B', '2'],
            accent: brand_accent_color(Brand::Wlmouse, 0, true),
        };
        for &size in &[16usize, 20, 24, 32] {
            let hi = rasterize_text_4x_alpha_in_zone(size, state, true);
            let lo = downsample_4x_box(&hi, size * SUPERSAMPLE_SCALE, size * SUPERSAMPLE_SCALE);
            let top_px = top_badge_reserved_px(size, true);
            let bar_top = size - bar_reserved_px(size, true);
            let mut segments = 0usize;
            let mut in_seg = false;
            for x in 0..size {
                let col_has_ink = (top_px..bar_top).any(|y| lo[y * size + x] > 0);
                if col_has_ink && !in_seg {
                    segments += 1;
                    in_seg = true;
                } else if !col_has_ink {
                    in_seg = false;
                }
            }
            assert_eq!(
                segments, 3,
                "multi-device badged 100 at {size}px must keep 3 cleanly separated digits, got {segments}"
            );
            let bgra = compose_tray_bgra_with_badge(size, &lo, state, true, Some(badge));
            // Top badge region must contain non-zero accent pixels
            assert!(
                bgra[..top_px * size].iter().any(|&p| (p >> 24) > 100),
                "expected visible top multi-device badge at {size}px"
            );
            let res = render_tray_icon_with_badge(size as i32, state, true, Some(badge));
            assert!(!res.used_fallback_app_icon);
            if let Some(h) = res.hicon {
                unsafe {
                    let _ = DestroyIcon(h);
                }
            }
        }
    }
}
