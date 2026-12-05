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
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, CreateBitmap,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_LEFT, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC, DeleteObject,
    DrawTextW, FF_SWISS, FW_BOLD, GdiFlush, HBITMAP, HDC, HGDIOBJ, OUT_TT_PRECIS, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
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

/// Visual state represented by the 1-slot taskbar tray icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconVisualState {
    pub percent: Option<u8>,
    pub charging: bool,
    pub sleeping: bool,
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
pub fn select_icon_colors(state: IconVisualState, light_taskbar: bool) -> (Rgb, Option<Rgb>) {
    let Some(pct) = state.percent else {
        let muted = if light_taskbar {
            Rgb::new(0x6E, 0x6E, 0x6E)
        } else {
            Rgb::new(0x9A, 0xA2, 0xAE)
        };
        return (muted, None);
    };

    if state.charging {
        let green = if light_taskbar {
            Rgb::new(0x0E, 0x7A, 0x24)
        } else {
            Rgb::new(0x3D, 0xE2, 0x6B)
        };
        return (green, Some(green));
    }

    if pct <= 20 {
        let red = if light_taskbar {
            Rgb::new(0xD1, 0x24, 0x2F)
        } else {
            Rgb::new(0xFF, 0x4D, 0x4F)
        };
        return (red, Some(red));
    }

    if state.sleeping {
        let dim = if light_taskbar {
            Rgb::new(0x66, 0x66, 0x66)
        } else {
            Rgb::new(0xA8, 0xB0, 0xBC)
        };
        return (dim, Some(dim));
    }

    let fg = if light_taskbar {
        Rgb::new(0x14, 0x14, 0x14)
    } else {
        Rgb::new(0xFF, 0xFF, 0xFF)
    };
    (fg, Some(fg))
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
    let af = u32::from(a);
    let r = (u32::from(c.r) * af + 127) / 255;
    let g = (u32::from(c.g) * af + 127) / 255;
    let b = (u32::from(c.b) * af + 127) / 255;
    (af << 24) | (r << 16) | (g << 8) | b
}

#[inline]
fn status_bar_height_px(size: usize, has_percent: bool) -> usize {
    if !has_percent {
        return 0;
    }
    if size >= 28 { 3 } else { 2 }
}

/// Composes final premultiplied BGRA pixel buffer (`size x size x 4`) from downsampled text alpha
/// plus a thin status bar along the bottom edge.
pub fn compose_tray_bgra(
    size: usize,
    text_alpha: &[u8],
    state: IconVisualState,
    light_taskbar: bool,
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

    if let (Some(pct), Some(bar_c)) = (state.percent, bar_rgb) {
        let pct = pct.min(100);
        let bar_h = status_bar_height_px(size, true);
        let track_rgb = if light_taskbar {
            Rgb::new(0x00, 0x00, 0x00)
        } else {
            Rgb::new(0xFF, 0xFF, 0xFF)
        };
        let track_px = premul_bgra_u32(track_rgb, 64);
        let fill_px = premul_bgra_u32(bar_c, 255);
        let margin = if size >= 24 { 1 } else { 0 };
        let inner_w = size.saturating_sub(margin * 2);
        let fill_w = if pct == 0 {
            0
        } else {
            (((inner_w as u32) * u32::from(pct) + 50) / 100).max(1) as usize
        };

        for y in (size - bar_h)..size {
            for x in margin..(size - margin) {
                let rel_x = x - margin;
                pixels[y * size + x] = if rel_x < fill_w { fill_px } else { track_px };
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

/// Renders the text at 4x resolution onto an oversized scratch DIB, optically crops and centers
/// the ink inside the text zone above the bottom status bar, and returns the `4*size x 4*size`
/// grayscale coverage buffer.
pub fn rasterize_text_4x_alpha(size: usize, state: IconVisualState) -> Vec<u8> {
    let hi = size * SUPERSAMPLE_SCALE;
    let mut dst = vec![0u8; hi * hi];
    if size == 0 {
        return dst;
    }

    let label = format_icon_label(state.percent);
    let mut wide: Vec<u16> = label.encode_utf16().collect();

    let bar_px = status_bar_height_px(size, state.percent.is_some());
    let gap_px = if bar_px > 0 { 1 } else { 0 };
    let text_zone_hi = hi.saturating_sub((bar_px + gap_px) * SUPERSAMPLE_SCALE);
    let target_max_w = hi;
    let target_max_h = text_zone_hi.saturating_sub(2).max(4);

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

        let is_three_digits = label.len() >= 3;
        let mut font_h = if is_three_digits {
            ((target_max_h as f32) * 1.38).round() as i32
        } else {
            ((target_max_h as f32) * 1.44).round() as i32
        };
        let mut char_w = if is_three_digits {
            ((font_h as f32) * 0.255).round().max(1.0) as i32
        } else {
            0
        };

        let mut luma = vec![0u8; sw * sh];
        let mut final_bounds = None;

        for _attempt in 0..5 {
            px.fill(0);
            let font = CreateFontW(
                -font_h.max(8),
                char_w,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Segoe UI"),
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
            if char_w > 0 {
                char_w = ((char_w as f32) * sx.min(sy) * 0.96).floor().max(1.0) as i32;
            }
        }

        SelectObject(dc.0, old_bmp);

        if let Some((min_x, min_y, max_x, max_y)) = final_bounds {
            let ink_w = (max_x - min_x + 1).min(hi);
            let ink_h = (max_y - min_y + 1).min(text_zone_hi);
            let dst_x0 = (hi - ink_w) / 2;
            let dst_y0 = (text_zone_hi - ink_h) / 2;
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

/// Renders a complete 4x-supersampled Win32 `HICON` with explicit zeroed monochrome AND-mask,
/// `GdiFlush()` synchronization, non-zero pixel check, and `LoadIconW(IDI_APPLICATION)` fallback.
/// Caller owns `result.hicon` and MUST destroy it via `DestroyIcon` after replacing/exiting.
pub fn render_tray_icon_checked(
    size: i32,
    state: IconVisualState,
    light_taskbar: bool,
) -> IconRenderResult {
    let size_u = size.clamp(16, 64) as usize;
    let size_i = size_u as i32;
    let total_pixels = size_u * size_u;

    let hi_alpha = rasterize_text_4x_alpha(size_u, state);
    let lo_alpha = downsample_4x_box(
        &hi_alpha,
        size_u * SUPERSAMPLE_SCALE,
        size_u * SUPERSAMPLE_SCALE,
    );
    let bgra = compose_tray_bgra(size_u, &lo_alpha, state, light_taskbar);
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
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size_i,
                biHeight: -size_i, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(color_bmp) = CreateDIBSection(Some(dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            return None;
        };
        let _color_guard = OwnedGdiObj(HGDIOBJ(color_bmp.0));
        if bits.is_null() {
            return None;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u32, size_u * size_u);
        dst.copy_from_slice(bgra);
        let _ = GdiFlush();

        // Explicit zeroed WORD-aligned 1-bit monochrome AND mask (never pass NULL to CreateBitmap,
        // which leaves mask bits uninitialized and can make icons invisible).
        let mask_stride = size_u.div_ceil(16) * 2;
        let mask_bits = vec![0u8; mask_stride * size_u];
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
        assert!(normal_dark.1.is_some());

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
}
