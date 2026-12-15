//! Win11 Fluent Design 4x supersampled premultiplied BGRA renderer for the taskbar `[🖱️ 86%]` widget.
//!
//! Renders directly to a premultiplied BGRA surface intended for `UpdateLayeredWindow(..., ULW_ALPHA)`:
//! - Left: 4x supersampled Win11 official `Segoe Fluent Icons` `\u{E962}` (Mouse) vector glyph,
//!   falling back to `Segoe MDL2 Assets` `\u{E962}` or a crisp 1.1px thin-line SDF mouse with button divider.
//! - Right: `Segoe UI Variable Text` (fallback `Segoe UI`) Regular ~12px digits matching the Win11
//!   taskbar clock, paired with an 80%-scale secondary-toned `%` symbol for crisp visual hierarchy.
//! - Bottom: minimalist 1.8px full-pill rounded micro progress bar (8% subtle track + Fluent blue /
//!   emerald green charging / soft red <= 20% fill).
//! - Background: fully transparent when idle (`alpha = 1` hit-testable interior), lifting to an
//!   ultra-subtle Win11 rounded hover plate (`rgba(0,0,0,0.04)` light / `rgba(255,255,255,0.08)` dark).

use std::ffi::c_void;

use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DT_LEFT, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC, DeleteObject,
    DrawTextW, FF_SWISS, FW_MEDIUM, FW_REGULAR, FW_SEMIBOLD, GGI_MARK_NONEXISTING_GLYPHS, GdiFlush,
    GetGlyphIndicesW, GetTextFaceW, HDC, HGDIOBJ, OUT_TT_PRECIS, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::core::{PCWSTR, w};

use crate::icon::{IconVisualState, Rgb, SUPERSAMPLE_SCALE, downsample_4x_box, find_ink_bounds};
use crate::settings::WidgetSize;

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

/// One mouse slot rendered inside the taskbar widget (1 slot = classic `[🖱️ 86%]`; 2+ slots = dual-row micro-capsules).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WidgetSlot {
    pub device_key: String,
    pub short_name: String,
    pub visual: IconVisualState,
    pub tooltip: String,
}

/// Rendered premultiplied BGRA surface ready for `UpdateLayeredWindow`.
#[derive(Clone, Debug)]
pub struct WidgetSurface {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u32>,
    /// Physical-pixel horizontal `(x0, x1)` bounds of each rendered device slot.
    pub slot_rects: Vec<(i32, i32)>,
}

/// Complete Win11 Fluent color palette for the taskbar widget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluentPalette {
    pub icon_fg: Rgb,
    pub digit_fg: Rgb,
    pub percent_fg: Rgb,
    pub bar_track: (Rgb, u8),
    pub bar_fill: Option<(Rgb, u8)>,
    pub hover_fill: (Rgb, u8),
    pub hover_border: (Rgb, u8),
}

/// Scales logical pixels at 96 DPI to physical pixels at `dpi` (rounded to nearest).
pub fn scale_px(logical: i32, dpi: u32) -> i32 {
    let d = if dpi == 0 { 96 } else { dpi as i32 };
    (logical * d + 48) / 96
}

fn scale_px_f(logical: f32, dpi: u32) -> f32 {
    let d = if dpi == 0 { 96.0 } else { dpi as f32 };
    logical * d / 96.0
}

/// Formats the numeric part of the widget label (`"86"`, `"100"`, `"--"`).
pub fn format_widget_digits(percent: Option<u8>) -> String {
    match percent {
        Some(p) => p.min(100).to_string(),
        None => "--".to_string(),
    }
}

/// Formats the combined percentage label (`86%`, `100%`, `--%`).
#[cfg(test)]
pub fn format_widget_label(percent: Option<u8>) -> String {
    format!("{}%", format_widget_digits(percent))
}

/// Selects the Win11 Fluent palette adapting to taskbar light/dark theme and battery status.
pub fn select_fluent_palette(state: IconVisualState, light_taskbar: bool) -> FluentPalette {
    let (bar_track, hover_fill, hover_border) = if light_taskbar {
        (
            (Rgb::new(0x00, 0x00, 0x00), 20), // ~8% track
            (Rgb::new(0x00, 0x00, 0x00), 10), // ~4% subtle hover lift
            (Rgb::new(0x00, 0x00, 0x00), 16), // ~6% 1px soft border
        )
    } else {
        (
            (Rgb::new(0xFF, 0xFF, 0xFF), 21), // ~8% track
            (Rgb::new(0xFF, 0xFF, 0xFF), 20), // ~8% subtle hover lift
            (Rgb::new(0xFF, 0xFF, 0xFF), 24), // ~9.4% 1px soft border
        )
    };

    let Some(pct) = state.percent else {
        let (fg, pct_c) = if light_taskbar {
            (Rgb::new(0x66, 0x66, 0x66), Rgb::new(0x88, 0x88, 0x88))
        } else {
            (Rgb::new(0xA6, 0xA6, 0xA6), Rgb::new(0x78, 0x78, 0x78))
        };
        return FluentPalette {
            icon_fg: fg,
            digit_fg: fg,
            percent_fg: pct_c,
            bar_track,
            bar_fill: None,
            hover_fill,
            hover_border,
        };
    };

    if state.charging {
        let (green, pct_green) = if light_taskbar {
            (Rgb::new(0x10, 0x7C, 0x10), Rgb::new(0x4E, 0x8C, 0x4E))
        } else {
            (Rgb::new(0x28, 0xA7, 0x45), Rgb::new(0x7A, 0xC4, 0x8B))
        };
        return FluentPalette {
            icon_fg: green,
            digit_fg: green,
            percent_fg: pct_green,
            bar_track,
            bar_fill: Some((green, 255)),
            hover_fill,
            hover_border,
        };
    }

    if pct <= 20 {
        let (red, pct_red) = if light_taskbar {
            (Rgb::new(0xD1, 0x34, 0x38), Rgb::new(0xB8, 0x68, 0x6A))
        } else {
            (Rgb::new(0xE8, 0x4C, 0x50), Rgb::new(0xC9, 0x82, 0x84))
        };
        return FluentPalette {
            icon_fg: red,
            digit_fg: red,
            percent_fg: pct_red,
            bar_track,
            bar_fill: Some((red, 255)),
            hover_fill,
            hover_border,
        };
    }

    let fluent_blue = if light_taskbar {
        Rgb::new(0x00, 0x67, 0xC0)
    } else {
        Rgb::new(0x4C, 0xC2, 0xFF)
    };

    if state.sleeping {
        let (fg, pct_c, bar_gray) = if light_taskbar {
            (
                Rgb::new(0x66, 0x66, 0x66),
                Rgb::new(0x88, 0x88, 0x88),
                Rgb::new(0x8A, 0x8A, 0x8A),
            )
        } else {
            (
                Rgb::new(0xA6, 0xA6, 0xA6),
                Rgb::new(0x78, 0x78, 0x78),
                Rgb::new(0x84, 0x84, 0x84),
            )
        };
        return FluentPalette {
            icon_fg: fg,
            digit_fg: fg,
            percent_fg: pct_c,
            bar_track,
            bar_fill: Some((bar_gray, 165)),
            hover_fill,
            hover_border,
        };
    }

    let (fg, pct_c) = if light_taskbar {
        (Rgb::new(0x1B, 0x1B, 0x1B), Rgb::new(0x66, 0x66, 0x66))
    } else {
        (Rgb::new(0xF3, 0xF3, 0xF3), Rgb::new(0xB0, 0xB0, 0xB0))
    };

    FluentPalette {
        icon_fg: fg,
        digit_fg: fg,
        percent_fg: pct_c,
        bar_track,
        bar_fill: Some((fluent_blue, 255)),
        hover_fill,
        hover_border,
    }
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - (hx - r).max(0.0);
    let qy = py.abs() - (hy - r).max(0.0);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

#[inline]
fn cov_from_sd(sd: f32, aa: f32) -> f32 {
    ((aa - sd) / (2.0 * aa)).clamp(0.0, 1.0)
}

/// Refined 1.1px thin-line SDF mouse fallback (with left/right button divider horizontal line
/// and centered scroll wheel) used only when neither `Segoe Fluent Icons` nor `Segoe MDL2 Assets` is present.
pub fn rasterize_thin_mouse_fallback_4x(width: usize, height: usize) -> Vec<u8> {
    let hi_w = width * SUPERSAMPLE_SCALE;
    let hi_h = height * SUPERSAMPLE_SCALE;
    let mut out = vec![0u8; hi_w * hi_h];
    if hi_w == 0 || hi_h == 0 {
        return out;
    }

    let wf = hi_w as f32;
    let hf = hi_h as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;

    // 1.1px thin line matching Win11 Fluent system icons.
    let stroke = (wf * 0.11).max(4.0);
    let hx = wf * 0.5 - stroke * 0.5 - 0.5;
    let hy = hf * 0.5 - stroke * 0.5 - 0.5;
    let radius = (hx * 0.88).min(hy * 0.45);

    // Horizontal button divider at ~42% height + vertical top button seam + scroll wheel.
    let div_y = hf * 0.42;
    let div_x0 = cx - hx;
    let div_x1 = cx + hx;
    let wheel_y0 = hf * 0.17;
    let wheel_y1 = hf * 0.34;

    let aa = 1.0f32;
    for y in 0..hi_h {
        let py = y as f32 + 0.5;
        for x in 0..hi_w {
            let px = x as f32 + 0.5;
            let sd_body = sd_rounded_box(px - cx, py - cy, hx, hy, radius);
            let sd_outline = sd_body.abs() - stroke * 0.5;
            let mut cov = cov_from_sd(sd_outline, aa);

            // Inner horizontal L/R button divider clipped inside outer shell.
            if sd_body <= 0.0 {
                let sd_hdiv = sd_segment(px, py, div_x0, div_y, div_x1, div_y) - stroke * 0.42;
                let sd_vsplit = sd_segment(px, py, cx, cy - hy, cx, div_y) - stroke * 0.40;
                let sd_wheel = sd_segment(px, py, cx, wheel_y0, cx, wheel_y1) - stroke * 0.62;
                cov = cov
                    .max(cov_from_sd(sd_hdiv, aa))
                    .max(cov_from_sd(sd_vsplit, aa))
                    .max(cov_from_sd(sd_wheel, aa));
            }

            if cov > 0.0 {
                out[y * hi_w + x] = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn active_font_face_matches(dc: HDC, expected_prefix: &str) -> bool {
    let mut buf = [0u16; 64];
    let len = unsafe { GetTextFaceW(dc, Some(&mut buf)) };
    if len <= 0 {
        return false;
    }
    let actual = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]);
    actual
        .to_ascii_lowercase()
        .starts_with(&expected_prefix.to_ascii_lowercase())
}

/// Attempts to rasterize a single glyph or short string using `font_face` at 4x resolution,
/// verifying the font matched (when `require_exact_face` is true) and glyphs exist.
/// Returns `(downsampled_w, downsampled_h, downsampled_alpha)`.
fn rasterize_gdi_4x_downsampled(
    text: &str,
    font_face: PCWSTR,
    expected_face_prefix: Option<&str>,
    font_h_4x: i32,
    weight: i32,
    max_w_px: usize,
    check_glyph_exists: bool,
) -> Option<(usize, usize, Vec<u8>)> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }

    let max_hi_w = max_w_px * SUPERSAMPLE_SCALE;
    let mut cur_h = font_h_4x.max(24);
    // Keep generous clip-free padding while avoiding 8x8 (64x area) transient DIB over-allocation.
    let sw = (max_hi_w + 64).max(96);
    let sh = (cur_h as usize + 48).max(64);

    unsafe {
        let dc = OwnedDc(CreateCompatibleDC(None));
        if dc.0.0.is_null() {
            return None;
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
            return None;
        };
        let _bmp_guard = OwnedGdiObj(HGDIOBJ(bmp.0));
        if bits.is_null() {
            return None;
        }
        let old_bmp = SelectObject(dc.0, HGDIOBJ(bmp.0));
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, sw * sh);
        let mut luma = vec![0u8; sw * sh];
        let mut final_bounds = None;

        for attempt in 0..4 {
            px.fill(0);
            let font = CreateFontW(
                -cur_h.max(20),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                font_face,
            );
            let _font_guard = OwnedGdiObj(HGDIOBJ(font.0));
            let old_font = SelectObject(dc.0, HGDIOBJ(font.0));

            if attempt == 0 {
                if let Some(prefix) = expected_face_prefix
                    && !active_font_face_matches(dc.0, prefix)
                {
                    SelectObject(dc.0, old_font);
                    SelectObject(dc.0, old_bmp);
                    return None;
                }
                if check_glyph_exists {
                    let mut wide_nul = wide.clone();
                    wide_nul.push(0);
                    let mut glyphs = vec![0u16; wide.len()];
                    let res = GetGlyphIndicesW(
                        dc.0,
                        PCWSTR(wide_nul.as_ptr()),
                        wide.len() as i32,
                        glyphs.as_mut_ptr(),
                        GGI_MARK_NONEXISTING_GLYPHS,
                    );
                    if res == u32::MAX || glyphs.contains(&0xFFFF) {
                        SelectObject(dc.0, old_font);
                        SelectObject(dc.0, old_bmp);
                        return None;
                    }
                }
            }

            SetBkMode(dc.0, TRANSPARENT);
            SetTextColor(dc.0, COLORREF(0x00FF_FFFF));
            let mut rc = RECT {
                left: 20,
                top: 20,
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
            final_bounds = Some(bounds);
            if ink_w <= max_hi_w {
                break;
            }
            let ratio = (max_hi_w as f32) / (ink_w as f32) * 0.96;
            cur_h = ((cur_h as f32) * ratio).floor().max(20.0) as i32;
        }

        SelectObject(dc.0, old_bmp);

        let (min_x, min_y, max_x, max_y) = final_bounds?;
        let ink_w = max_x - min_x + 1;
        let ink_h = max_y - min_y + 1;
        let out_w = ink_w.div_ceil(SUPERSAMPLE_SCALE);
        let out_h = ink_h.div_ceil(SUPERSAMPLE_SCALE);
        let pad_w = out_w * SUPERSAMPLE_SCALE;
        let pad_h = out_h * SUPERSAMPLE_SCALE;
        let ox = (pad_w - ink_w) / 2;
        let oy = (pad_h - ink_h) / 2;

        let mut cropped_hi = vec![0u8; pad_w * pad_h];
        for y in 0..ink_h {
            let src_row = (min_y + y) * sw + min_x;
            let dst_row = (oy + y) * pad_w + ox;
            cropped_hi[dst_row..dst_row + ink_w].copy_from_slice(&luma[src_row..src_row + ink_w]);
        }

        let lo = downsample_4x_box(&cropped_hi, pad_w, pad_h);
        Some((out_w, out_h, lo))
    }
}

/// Rasterizes the Win11 mouse icon using `Segoe Fluent Icons` `\u{E962}`, falling back to
/// `Segoe MDL2 Assets` `\u{E962}`, or our 1.1px thin-line SDF mouse with button divider, at an
/// explicit logical point height and width cap.
pub fn rasterize_fluent_mouse_icon_sized(
    logical_pt: f32,
    max_w_logical: i32,
    dpi: u32,
) -> (usize, usize, Vec<u8>) {
    let icon_h_4x = (scale_px_f(logical_pt, dpi) * SUPERSAMPLE_SCALE as f32).round() as i32;
    let max_w_px = scale_px(max_w_logical, dpi).max(9) as usize;
    let glyph = "\u{E962}";

    if let Some(res) = rasterize_gdi_4x_downsampled(
        glyph,
        w!("Segoe Fluent Icons"),
        Some("Segoe Fluent Icons"),
        icon_h_4x,
        FW_REGULAR.0 as i32,
        max_w_px,
        true,
    ) {
        return res;
    }

    if let Some(res) = rasterize_gdi_4x_downsampled(
        glyph,
        w!("Segoe MDL2 Assets"),
        Some("Segoe MDL2 Assets"),
        icon_h_4x,
        FW_REGULAR.0 as i32,
        max_w_px,
        true,
    ) {
        return res;
    }

    let fb_w = scale_px((max_w_logical - 2).max(9), dpi).max(8) as usize;
    let fb_h = scale_px(logical_pt.round() as i32 - 1, dpi).max(11) as usize;
    let hi = rasterize_thin_mouse_fallback_4x(fb_w, fb_h);
    let lo = downsample_4x_box(&hi, fb_w * SUPERSAMPLE_SCALE, fb_h * SUPERSAMPLE_SCALE);
    (fb_w, fb_h, lo)
}

/// Refined 1.1px thin-line SDF gear fallback used only if neither `Segoe Fluent Icons` nor
/// `Segoe MDL2 Assets` is installed on the host OS.
fn rasterize_gear_fallback_4x(width: usize, height: usize) -> Vec<u8> {
    let hi_w = width * SUPERSAMPLE_SCALE;
    let hi_h = height * SUPERSAMPLE_SCALE;
    let mut out = vec![0u8; hi_w * hi_h];
    if hi_w == 0 || hi_h == 0 {
        return out;
    }
    let wf = hi_w as f32;
    let hf = hi_h as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let r_outer = wf.min(hf) * 0.44;
    let r_ring = r_outer * 0.72;
    let r_inner = r_outer * 0.34;
    let stroke = (r_outer * 0.19).max(3.5);
    let aa = 1.0f32;

    for y in 0..hi_h {
        let py = y as f32 + 0.5 - cy;
        for x in 0..hi_w {
            let px = x as f32 + 0.5 - cx;
            let dist = (px * px + py * py).sqrt();
            let angle = py.atan2(px);
            // Smooth 8-tooth sinusoidal cog profile around the outer ring.
            let tooth = ((angle * 8.0).cos() * 0.5 + 0.5).powf(2.0);
            let r_profile = r_ring + (r_outer - r_ring) * tooth;
            let sd_outer = (dist - r_profile).abs() - stroke * 0.5;
            let sd_hole = (dist - r_inner).abs() - stroke * 0.46;
            let cov = cov_from_sd(sd_outer, aa).max(cov_from_sd(sd_hole, aa));
            if cov > 0.0 {
                out[y * hi_w + x] = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Rasterizes the Win11 Settings gear glyph (`\u{E713}`) using `Segoe Fluent Icons`,
/// falling back to `Segoe MDL2 Assets` `\u{E713}` (Win10), or a 4x SDF gear, via 4x
/// supersampling + 4x4 box-filter downsampling for zero-aliasing smoothness.
pub fn rasterize_fluent_gear_icon(
    logical_pt: f32,
    max_w_logical: i32,
    dpi: u32,
) -> (usize, usize, Vec<u8>) {
    let icon_h_4x = (scale_px_f(logical_pt, dpi) * SUPERSAMPLE_SCALE as f32).round() as i32;
    let max_w_px = scale_px(max_w_logical, dpi).max(10) as usize;
    let glyph = "\u{E713}";

    if let Some(res) = rasterize_gdi_4x_downsampled(
        glyph,
        w!("Segoe Fluent Icons"),
        Some("Segoe Fluent Icons"),
        icon_h_4x,
        FW_REGULAR.0 as i32,
        max_w_px,
        true,
    ) {
        return res;
    }

    if let Some(res) = rasterize_gdi_4x_downsampled(
        glyph,
        w!("Segoe MDL2 Assets"),
        Some("Segoe MDL2 Assets"),
        icon_h_4x,
        FW_REGULAR.0 as i32,
        max_w_px,
        true,
    ) {
        return res;
    }

    let fb = scale_px(max_w_logical, dpi).max(12) as usize;
    let hi = rasterize_gear_fallback_4x(fb, fb);
    let lo = downsample_4x_box(&hi, fb * SUPERSAMPLE_SCALE, fb * SUPERSAMPLE_SCALE);
    (fb, fb, lo)
}

#[inline]
fn premul_pixel(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let af = u32::from(a);
    let pr = (u32::from(r) * af + 127) / 255;
    let pg = (u32::from(g) * af + 127) / 255;
    let pb = (u32::from(b) * af + 127) / 255;
    (af << 24) | (pr << 16) | (pg << 8) | pb
}

#[inline]
fn over_premul(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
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
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

/// Renders a Win11 native Fluent Toggle Switch capsule + circular thumb dot using 4x SDF
/// supersampling and 4x4 box-filter downsampling into a premultiplied BGRA buffer ready for
/// `GdiAlphaBlend` (`AC_SRC_ALPHA`).
pub fn render_toggle_switch_bgra(
    width: usize,
    height: usize,
    checked: bool,
    hovered: bool,
    light: bool,
) -> Vec<u32> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let hi_w = width * SUPERSAMPLE_SCALE;
    let hi_h = height * SUPERSAMPLE_SCALE;
    let mut hi = vec![0u32; hi_w * hi_h];

    let wf = hi_w as f32;
    let hf = hi_h as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let pad = 2.0f32;
    let hx = (wf * 0.5 - pad).max(4.0);
    let hy = (hf * 0.5 - pad).max(4.0);
    let radius = hy;
    let border_w = (SUPERSAMPLE_SCALE as f32 * 1.15).max(4.0);
    let aa = 1.0f32;

    let (track_rgb, track_a, border_opt, knob_rgb, knob_r_ratio, knob_cx) = if checked {
        let fill = if light {
            if hovered {
                (0x18, 0x76, 0xCA)
            } else {
                (0x00, 0x67, 0xC0)
            }
        } else if hovered {
            (0x63, 0xCB, 0xFF)
        } else {
            (0x4C, 0xC2, 0xFF)
        };
        let knob = if light {
            (0xFF, 0xFF, 0xFF)
        } else {
            (0x14, 0x14, 0x14)
        };
        (fill, 255u8, None, knob, 0.31f32, wf - pad - hy)
    } else {
        let (fill, fill_a, border, knob) = if light {
            (
                (0x00, 0x00, 0x00),
                if hovered { 18u8 } else { 8u8 },
                (0x88, 0x88, 0x88),
                (0x5C, 0x5C, 0x5C),
            )
        } else {
            (
                (0xFF, 0xFF, 0xFF),
                if hovered { 22u8 } else { 10u8 },
                (0x9A, 0x9A, 0x9A),
                (0xCE, 0xCE, 0xCE),
            )
        };
        (fill, fill_a, Some(border), knob, 0.28f32, pad + hy)
    };
    let knob_r = (hf * knob_r_ratio).max(8.0);

    for y in 0..hi_h {
        let py = y as f32 + 0.5;
        let dy_k = py - cy;
        for x in 0..hi_w {
            let px = x as f32 + 0.5;
            let sd_cap = sd_rounded_box(px - cx, dy_k, hx, hy, radius);
            let mut px_out = 0u32;

            // Track interior fill
            let fill_cov = cov_from_sd(sd_cap, aa);
            if fill_cov > 0.0 {
                let a = (fill_cov * f32::from(track_a)).round().clamp(0.0, 255.0) as u8;
                px_out = over_premul(
                    px_out,
                    premul_pixel(track_rgb.0, track_rgb.1, track_rgb.2, a),
                );
            }

            // Crisp 1.15px inner border when OFF
            if let Some((br, bg, bb)) = border_opt {
                let sd_ring = (sd_cap + border_w * 0.5).abs() - border_w * 0.5;
                let ring_cov = cov_from_sd(sd_ring, aa);
                if ring_cov > 0.0 {
                    let a = (ring_cov * 255.0).round().clamp(0.0, 255.0) as u8;
                    px_out = over_premul(px_out, premul_pixel(br, bg, bb, a));
                }
            }

            // Circular thumb knob
            let dx_k = px - knob_cx;
            let sd_knob = (dx_k * dx_k + dy_k * dy_k).sqrt() - knob_r;
            let knob_cov = cov_from_sd(sd_knob, aa);
            if knob_cov > 0.0 {
                let a = (knob_cov * 255.0).round().clamp(0.0, 255.0) as u8;
                px_out = over_premul(px_out, premul_pixel(knob_rgb.0, knob_rgb.1, knob_rgb.2, a));
            }

            hi[y * hi_w + x] = px_out;
        }
    }

    // 4x4 box-filter downsample in premultiplied BGRA space
    let mut lo = vec![0u32; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut sa = 0u32;
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            for sy in 0..SUPERSAMPLE_SCALE {
                let row = (y * SUPERSAMPLE_SCALE + sy) * hi_w + x * SUPERSAMPLE_SCALE;
                for sx in 0..SUPERSAMPLE_SCALE {
                    let p = hi[row + sx];
                    sa += (p >> 24) & 0xFF;
                    sr += (p >> 16) & 0xFF;
                    sg += (p >> 8) & 0xFF;
                    sb += p & 0xFF;
                }
            }
            let a = (sa + 8) / 16;
            let r = (sr + 8) / 16;
            let g = (sg + 8) / 16;
            let b = (sb + 8) / 16;
            lo[y * width + x] = (a << 24) | (r << 16) | (g << 8) | b;
        }
    }
    lo
}

/// Rasterizes the default Win11 mouse icon (`14.5pt`, max `13px`).
#[cfg(test)]
pub fn rasterize_fluent_mouse_icon(dpi: u32) -> (usize, usize, Vec<u8>) {
    rasterize_fluent_mouse_icon_sized(14.5, 13, dpi)
}

fn rasterize_ui_text(
    text: &str,
    logical_pt: f32,
    weight: i32,
    dpi: u32,
    max_w_px: usize,
) -> (usize, usize, Vec<u8>) {
    let h_4x = (scale_px_f(logical_pt, dpi) * SUPERSAMPLE_SCALE as f32).round() as i32;
    if let Some(res) = rasterize_gdi_4x_downsampled(
        text,
        w!("Segoe UI Variable Text"),
        Some("Segoe UI Variable"),
        h_4x,
        weight,
        max_w_px,
        false,
    ) {
        return res;
    }
    rasterize_gdi_4x_downsampled(text, w!("Segoe UI"), None, h_4x, weight, max_w_px, false)
        .unwrap_or((0, 0, Vec::new()))
}

#[inline]
fn premul_bgra(c: Rgb, a: u8) -> u32 {
    let af = u32::from(a);
    let r = (u32::from(c.r) * af + 127) / 255;
    let g = (u32::from(c.g) * af + 127) / 255;
    let b = (u32::from(c.b) * af + 127) / 255;
    (af << 24) | (r << 16) | (g << 8) | b
}

#[inline]
fn blend_src_over(dst: u32, src_rgb: Rgb, src_a: u8) -> u32 {
    if src_a == 0 {
        return dst;
    }
    if src_a == 255 {
        return premul_bgra(src_rgb, 255);
    }
    let sa = u32::from(src_a);
    let inv = 255 - sa;

    let sr = (u32::from(src_rgb.r) * sa + 127) / 255;
    let sg = (u32::from(src_rgb.g) * sa + 127) / 255;
    let sb = (u32::from(src_rgb.b) * sa + 127) / 255;

    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let oa = (sa + (da * inv + 127) / 255).min(255);
    let or = (sr + (dr * inv + 127) / 255).min(255);
    let og = (sg + (dg * inv + 127) / 255).min(255);
    let ob = (sb + (db * inv + 127) / 255).min(255);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

#[allow(clippy::too_many_arguments)]
fn blit_alpha(
    canvas: &mut [u32],
    cw: usize,
    ch: usize,
    alpha: &[u8],
    aw: usize,
    ah: usize,
    dx0: usize,
    dy0: usize,
    fg: Rgb,
    opacity: u8,
) {
    if opacity == 0 {
        return;
    }
    for y in 0..ah {
        let dy = dy0 + y;
        if dy >= ch {
            break;
        }
        for x in 0..aw {
            let dx = dx0 + x;
            if dx >= cw {
                break;
            }
            let raw_a = alpha[y * aw + x];
            if raw_a > 0 {
                let a = if opacity == 255 {
                    raw_a
                } else {
                    ((u32::from(raw_a) * u32::from(opacity) + 127) / 255) as u8
                };
                if a > 0 {
                    let idx = dy * cw + dx;
                    canvas[idx] = blend_src_over(canvas[idx], fg, a);
                }
            }
        }
    }
}

/// Renders a 4x supersampled full-pill rounded bar mask (`bar_w x bar_box_h`) for ultra-smooth
/// 1.5~2px micro progress bar ends.
fn rasterize_pill_bar_alpha(
    bar_w: usize,
    bar_box_h: usize,
    fill_w_f: f32,
    pill_h_px: f32,
) -> Vec<u8> {
    if bar_w == 0 || bar_box_h == 0 || fill_w_f <= 0.0 {
        return vec![0u8; bar_w * bar_box_h];
    }
    let hi_w = bar_w * SUPERSAMPLE_SCALE;
    let hi_h = bar_box_h * SUPERSAMPLE_SCALE;
    let mut hi = vec![0u8; hi_w * hi_h];

    let fw = (fill_w_f * SUPERSAMPLE_SCALE as f32).min(hi_w as f32);
    let fh = (pill_h_px * SUPERSAMPLE_SCALE as f32).min(hi_h as f32);
    let hx = fw * 0.5;
    let hy = fh * 0.5;
    let cx = hx;
    let cy = hi_h as f32 * 0.5;
    let r = hy.min(hx);

    for y in 0..hi_h {
        let py = y as f32 + 0.5 - cy;
        for x in 0..hi_w {
            let px = x as f32 + 0.5 - cx;
            let sd = sd_rounded_box(px, py, hx, hy, r);
            let cov = cov_from_sd(sd, 0.9);
            if cov > 0.0 {
                hi[y * hi_w + x] = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    downsample_4x_box(&hi, hi_w, hi_h)
}

/// Renders the legacy compact Win11 Fluent `[🖱️ 86%]` taskbar widget (retained for regression tests).
#[cfg(test)]
pub fn render_widget_surface(
    state: IconVisualState,
    dpi: u32,
    bar_client_h: i32,
    light_taskbar: bool,
    hovered: bool,
) -> WidgetSurface {
    let dpi = if dpi == 0 { 96 } else { dpi };
    let palette = select_fluent_palette(state, light_taskbar);

    let pad_x = scale_px(5, dpi).max(4) as usize;
    let icon_text_gap = scale_px(4, dpi).max(3) as usize;
    let pct_gap = scale_px(1, dpi).max(1) as usize;

    // 1. Official Win11 Fluent mouse icon + clock-matched digits + 80%-scale `%`.
    let (mouse_w, mouse_h, mouse_alpha) = rasterize_fluent_mouse_icon(dpi);

    let digits = format_widget_digits(state.percent);
    // Medium (500) at 96 DPI keeps 1px strokes crisp; Regular (400) at >=125% DPI matches Win11 clock.
    let digit_weight = if dpi <= 96 {
        FW_MEDIUM.0 as i32
    } else {
        FW_REGULAR.0 as i32
    };
    let max_digits_w = scale_px(24, dpi).max(18) as usize;
    let (digits_w, digits_h, digits_alpha) =
        rasterize_ui_text(&digits, 12.2, digit_weight, dpi, max_digits_w);

    let max_pct_w = scale_px(10, dpi).max(7) as usize;
    let (pct_w, pct_h, pct_alpha) =
        rasterize_ui_text("%", 9.8, FW_REGULAR.0 as i32, dpi, max_pct_w);

    let text_w = digits_w + pct_gap + pct_w;
    let content_w = mouse_w + icon_text_gap + text_w;

    // Compact 50..58 logical px target (allows up to 60 logical px if `100%` needs extra breathing room).
    let min_w = scale_px(50, dpi).max(46) as usize;
    let max_w = if digits.len() >= 3 {
        scale_px(60, dpi).max(min_w as i32) as usize
    } else {
        scale_px(58, dpi).max(min_w as i32) as usize
    };
    let width = (content_w + pad_x * 2).clamp(min_w, max_w);

    let default_h = scale_px(40, dpi);
    let min_h = scale_px(26, dpi);
    let height = if bar_client_h > 0 {
        (bar_client_h - scale_px(8, dpi)).clamp(min_h, default_h)
    } else {
        default_h
    } as usize;

    let mut bgra = vec![0u32; width * height];
    let radius = (scale_px(4, dpi) as f32).max(2.0);
    let hx = width as f32 * 0.5;
    let hy = height as f32 * 0.5;
    let border_w = (dpi as f32 / 96.0).clamp(1.0, 2.0);

    // 2. Transparent hit-testable background (`alpha = 1` idle, subtle Win11 hover pill when hovered).
    for y in 0..height {
        let py = y as f32 + 0.5 - hy;
        for x in 0..width {
            let px = x as f32 + 0.5 - hx;
            let sd = sd_rounded_box(px, py, hx - 0.5, hy - 0.5, radius);
            if hovered {
                let fill_cov = cov_from_sd(sd, 0.75);
                if fill_cov > 0.0 {
                    let (fill_rgb, fill_a) = palette.hover_fill;
                    let (border_rgb, border_a) = palette.hover_border;
                    let fa = (fill_cov * f32::from(fill_a)).round().clamp(0.0, 255.0) as u8;
                    let mut p = premul_bgra(fill_rgb, fa);
                    let border_sd = (sd + border_w * 0.5).abs() - border_w * 0.5;
                    let bc = cov_from_sd(border_sd, 0.75);
                    if bc > 0.0 {
                        let ba = (bc * f32::from(border_a)).round().clamp(0.0, 255.0) as u8;
                        p = blend_src_over(p, border_rgb, ba);
                    }
                    bgra[y * width + x] = p;
                }
            } else if sd <= 0.0 {
                // Alpha = 1/255: visually invisible over taskbar, keeps entire pill hit-testable.
                bgra[y * width + x] = 0x0100_0000;
            }
        }
    }

    // 3. Optically centered vertical stack: [mouse + digits + small %] + 3px gap + 1.8px micro bar.
    let row_h = mouse_h.max(digits_h).max(pct_h);
    let bar_gap = scale_px(3, dpi).max(2) as usize;
    let pill_h_px = scale_px_f(1.8, dpi).clamp(1.6, 4.0);
    let bar_box_h = pill_h_px.ceil() as usize;
    let stack_h = row_h + bar_gap + bar_box_h;
    let stack_y0 = height.saturating_sub(stack_h) / 2;

    let group_x0 = width.saturating_sub(content_w) / 2;
    let mouse_y0 = stack_y0 + row_h.saturating_sub(mouse_h) / 2;
    let digits_x0 = group_x0 + mouse_w + icon_text_gap;
    let digits_y0 = stack_y0 + row_h.saturating_sub(digits_h) / 2;
    // Align smaller `%` cleanly to the bottom baseline of the digits.
    let pct_x0 = digits_x0 + digits_w + pct_gap;
    let pct_y0 = digits_y0 + digits_h.saturating_sub(pct_h);

    blit_alpha(
        &mut bgra,
        width,
        height,
        &mouse_alpha,
        mouse_w,
        mouse_h,
        group_x0,
        mouse_y0,
        palette.icon_fg,
        255,
    );
    blit_alpha(
        &mut bgra,
        width,
        height,
        &digits_alpha,
        digits_w,
        digits_h,
        digits_x0,
        digits_y0,
        palette.digit_fg,
        255,
    );
    blit_alpha(
        &mut bgra,
        width,
        height,
        &pct_alpha,
        pct_w,
        pct_h,
        pct_x0,
        pct_y0,
        palette.percent_fg,
        255,
    );

    // 4. Minimalist 1.8px full-pill rounded micro progress bar directly beneath the row.
    let bar_w = content_w.clamp(
        scale_px(34, dpi) as usize,
        width.saturating_sub(pad_x * 2).max(16),
    );
    let bar_x0 = width.saturating_sub(bar_w) / 2;
    let bar_y0 = stack_y0 + row_h + bar_gap;

    let track_alpha = rasterize_pill_bar_alpha(bar_w, bar_box_h, bar_w as f32, pill_h_px);
    let (track_rgb, track_a) = palette.bar_track;
    blit_alpha(
        &mut bgra,
        width,
        height,
        &track_alpha,
        bar_w,
        bar_box_h,
        bar_x0,
        bar_y0,
        track_rgb,
        track_a,
    );

    if let (Some(pct), Some((fill_rgb, fill_a))) = (state.percent, palette.bar_fill) {
        let pct = pct.min(100);
        if pct > 0 {
            let fill_w_f = ((bar_w as f32) * (f32::from(pct) / 100.0)).max(pill_h_px);
            let fill_alpha = rasterize_pill_bar_alpha(bar_w, bar_box_h, fill_w_f, pill_h_px);
            blit_alpha(
                &mut bgra,
                width,
                height,
                &fill_alpha,
                bar_w,
                bar_box_h,
                bar_x0,
                bar_y0,
                fill_rgb,
                fill_a,
            );
        }
    }

    WidgetSurface {
        width: width as i32,
        height: height as i32,
        bgra,
        slot_rects: vec![(0, width as i32)],
    }
}

#[derive(Clone, Copy)]
struct DualRowMetrics {
    slot_w_logical: i32,
    slot_gap_logical: i32,
    pad_x_logical: i32,
    show_icon: bool,
    micro_card_plate: bool,
    icon_pt: f32,
    icon_max_w_logical: i32,
    icon_gap_logical: i32,
    label_pt: f32,
    digit_pt: f32,
    pct_pt: f32,
    row_gap_logical: i32,
    bar_gap_logical: i32,
    pill_h_logical: f32,
    min_bar_w_logical: i32,
    max_bar_inset: i32,
    default_h_logical: i32,
}

const fn dual_row_metrics(size: WidgetSize) -> DualRowMetrics {
    match size {
        WidgetSize::Compact => DualRowMetrics {
            slot_w_logical: 46,
            slot_gap_logical: 2,
            pad_x_logical: 3,
            show_icon: false,
            micro_card_plate: false,
            icon_pt: 0.0,
            icon_max_w_logical: 0,
            icon_gap_logical: 0,
            label_pt: 8.8,
            digit_pt: 10.6,
            pct_pt: 8.2,
            row_gap_logical: 2,
            bar_gap_logical: 2,
            pill_h_logical: 1.5,
            min_bar_w_logical: 32,
            max_bar_inset: 8,
            default_h_logical: 40,
        },
        WidgetSize::Standard => DualRowMetrics {
            slot_w_logical: 64,
            slot_gap_logical: 4,
            pad_x_logical: 5,
            show_icon: true,
            micro_card_plate: true,
            icon_pt: 15.5,
            icon_max_w_logical: 14,
            icon_gap_logical: 4,
            label_pt: 8.6,
            digit_pt: 11.8,
            pct_pt: 8.6,
            row_gap_logical: 2,
            bar_gap_logical: 3,
            pill_h_logical: 1.8,
            min_bar_w_logical: 42,
            max_bar_inset: 8,
            default_h_logical: 40,
        },
        WidgetSize::Large => DualRowMetrics {
            slot_w_logical: 76,
            slot_gap_logical: 5,
            pad_x_logical: 6,
            show_icon: true,
            micro_card_plate: true,
            icon_pt: 18.0,
            icon_max_w_logical: 17,
            icon_gap_logical: 5,
            label_pt: 9.8,
            digit_pt: 13.4,
            pct_pt: 9.8,
            row_gap_logical: 2,
            bar_gap_logical: 3,
            pill_h_logical: 2.0,
            min_bar_w_logical: 52,
            max_bar_inset: 6,
            default_h_logical: 42,
        },
    }
}

/// Renders the unified single- and multi-device taskbar widget layout:
/// - `Compact`: ultra-narrow pure dual-row text (`short_name` + `%` + slender bar).
/// - `Standard` / `Large`: Win11 Fluent micro-card with left `Segoe Fluent Icons` mouse glyph,
///   right dual-row (`short_name` + bold/medium `%`), subtle resting surface plate, and content-
///   aligned rounded progress bar.
pub fn render_multi_widget_surface(
    slots: &[WidgetSlot],
    size: WidgetSize,
    dpi: u32,
    bar_client_h: i32,
    light_taskbar: bool,
    hovered_slot: Option<usize>,
) -> WidgetSurface {
    let placeholder;
    let effective_slots: &[WidgetSlot] = if slots.is_empty() {
        placeholder = [WidgetSlot {
            device_key: String::new(),
            short_name: "Mouse".to_string(),
            visual: IconVisualState {
                percent: None,
                charging: false,
                sleeping: false,
            },
            tooltip: String::new(),
        }];
        &placeholder
    } else {
        slots
    };

    let dpi = if dpi == 0 { 96 } else { dpi };
    let m = dual_row_metrics(size);
    let n = effective_slots.len();
    let slot_w = scale_px(m.slot_w_logical, dpi).max(40) as usize;
    let slot_gap = scale_px(m.slot_gap_logical, dpi).max(2) as usize;
    let width = n * slot_w + (n.saturating_sub(1)) * slot_gap;

    let default_h = scale_px(m.default_h_logical, dpi);
    let min_h = scale_px(28, dpi);
    let height = if bar_client_h > 0 {
        (bar_client_h - scale_px(m.max_bar_inset, dpi)).clamp(min_h, default_h)
    } else {
        default_h
    } as usize;

    let mut bgra = vec![0u32; width * height];
    let mut slot_rects = Vec::with_capacity(n);

    let radius = (scale_px(if m.micro_card_plate { 5 } else { 4 }, dpi) as f32).max(2.0);
    let border_w = (dpi as f32 / 96.0).clamp(1.0, 2.0);
    let pad_x = scale_px(m.pad_x_logical, dpi).max(2) as usize;
    let pct_gap = scale_px(1, dpi).max(1) as usize;
    let row_gap = scale_px(m.row_gap_logical, dpi).max(1) as usize;
    let bar_gap = scale_px(m.bar_gap_logical, dpi).max(2) as usize;
    let pill_h_px = scale_px_f(m.pill_h_logical, dpi).clamp(1.4, 4.5);
    let bar_box_h = pill_h_px.ceil() as usize;
    let label_weight = if dpi <= 96 {
        FW_MEDIUM.0 as i32
    } else {
        FW_REGULAR.0 as i32
    };
    let digit_weight = match size {
        WidgetSize::Large => FW_SEMIBOLD.0 as i32,
        WidgetSize::Standard => FW_MEDIUM.0 as i32,
        WidgetSize::Compact => {
            if dpi <= 96 {
                FW_MEDIUM.0 as i32
            } else {
                FW_REGULAR.0 as i32
            }
        }
    };

    let inner_w = slot_w.saturating_sub(pad_x * 2).max(16);
    let max_pct_w = scale_px(12, dpi).max(7) as usize;
    let (pct_w, pct_h, pct_alpha) =
        rasterize_ui_text("%", m.pct_pt, FW_REGULAR.0 as i32, dpi, max_pct_w);

    let icon_glyph = if m.show_icon {
        Some(rasterize_fluent_mouse_icon_sized(
            m.icon_pt,
            m.icon_max_w_logical,
            dpi,
        ))
    } else {
        None
    };
    let icon_gap = scale_px(m.icon_gap_logical, dpi).max(3) as usize;

    // Subtle resting & hover micro-card surface plates for Standard/Large Fluent cards.
    let (card_idle_fill, card_idle_border, card_hover_fill, card_hover_border) = if light_taskbar {
        (
            (Rgb::new(0xFF, 0xFF, 0xFF), 108u8),
            (Rgb::new(0x00, 0x00, 0x00), 15u8),
            (Rgb::new(0xFF, 0xFF, 0xFF), 175u8),
            (Rgb::new(0x00, 0x00, 0x00), 22u8),
        )
    } else {
        (
            (Rgb::new(0xFF, 0xFF, 0xFF), 11u8),
            (Rgb::new(0xFF, 0xFF, 0xFF), 18u8),
            (Rgb::new(0xFF, 0xFF, 0xFF), 23u8),
            (Rgb::new(0xFF, 0xFF, 0xFF), 30u8),
        )
    };

    for (idx, slot) in effective_slots.iter().enumerate() {
        let sx0 = idx * (slot_w + slot_gap);
        let sx1 = sx0 + slot_w;
        slot_rects.push((sx0 as i32, sx1 as i32));

        let palette = select_fluent_palette(slot.visual, light_taskbar);
        let is_hovered = hovered_slot == Some(idx);

        // 1. Per-slot surface plate:
        //    - Compact: invisible hit-testable interior (alpha=1) idle, Win11 hover plate on hover.
        //    - Standard/Large: subtle Win11 Fluent micro-card resting surface + border, lifting on hover.
        let hx = slot_w as f32 * 0.5;
        let hy = height as f32 * 0.5;
        let plate_colors = if m.micro_card_plate {
            if is_hovered {
                Some((card_hover_fill, card_hover_border))
            } else {
                Some((card_idle_fill, card_idle_border))
            }
        } else if is_hovered {
            Some((palette.hover_fill, palette.hover_border))
        } else {
            None
        };

        for y in 0..height {
            let py = y as f32 + 0.5 - hy;
            for lx in 0..slot_w {
                let px = lx as f32 + 0.5 - hx;
                let sd = sd_rounded_box(px, py, hx - 0.5, hy - 0.5, radius);
                let dst_idx = y * width + (sx0 + lx);
                if let Some(((fill_rgb, fill_a), (border_rgb, border_a))) = plate_colors {
                    let fill_cov = cov_from_sd(sd, 0.75);
                    if fill_cov > 0.0 {
                        let fa = (fill_cov * f32::from(fill_a)).round().clamp(0.0, 255.0) as u8;
                        let mut p = premul_bgra(fill_rgb, fa);
                        let border_sd = (sd + border_w * 0.5).abs() - border_w * 0.5;
                        let bc = cov_from_sd(border_sd, 0.75);
                        if bc > 0.0 {
                            let ba = (bc * f32::from(border_a)).round().clamp(0.0, 255.0) as u8;
                            p = blend_src_over(p, border_rgb, ba);
                        }
                        bgra[dst_idx] = p;
                    }
                } else if sd <= 0.0 {
                    bgra[dst_idx] = 0x0100_0000;
                }
            }
        }

        // Secondary muted gray for short model label (`V8s`, `TenZ`, `Huan`).
        let label_fg = if slot.visual.sleeping || slot.visual.percent.is_none() {
            Rgb::new(0x82, 0x82, 0x82)
        } else if m.show_icon {
            if light_taskbar {
                Rgb::new(0x5C, 0x5C, 0x5C)
            } else {
                Rgb::new(0xA8, 0xA8, 0xA8)
            }
        } else if light_taskbar {
            Rgb::new(0x38, 0x38, 0x38)
        } else {
            Rgb::new(0xD8, 0xD8, 0xD8)
        };

        let digits = format_widget_digits(slot.visual.percent);

        let (bar_w, bar_x0, bar_y0) = if let Some((icon_w, icon_h, ref icon_alpha)) = icon_glyph {
            // Standard / Large: Left thin-line Fluent mouse icon + Right dual-row text block.
            let right_max_w = inner_w.saturating_sub(icon_w + icon_gap).max(16);
            let (lbl_w, lbl_h, lbl_alpha) =
                rasterize_ui_text(&slot.short_name, m.label_pt, label_weight, dpi, right_max_w);
            let max_digits_w = right_max_w.saturating_sub(pct_w + pct_gap).max(12);
            let (dig_w, dig_h, dig_alpha) =
                rasterize_ui_text(&digits, m.digit_pt, digit_weight, dpi, max_digits_w);

            let row2_w = dig_w + pct_gap + pct_w;
            let row2_h = dig_h.max(pct_h);
            let right_w = lbl_w.max(row2_w);
            let text_block_h = lbl_h + row_gap + row2_h;
            let upper_h = icon_h.max(text_block_h);
            let content_w = icon_w + icon_gap + right_w;

            let stack_h = upper_h + bar_gap + bar_box_h;
            let stack_y0 = height.saturating_sub(stack_h) / 2;
            let content_x0 = sx0 + slot_w.saturating_sub(content_w) / 2;

            // Left icon vertically centered across both text rows
            let icon_y0 = stack_y0 + upper_h.saturating_sub(icon_h) / 2;
            blit_alpha(
                &mut bgra,
                width,
                height,
                icon_alpha,
                icon_w,
                icon_h,
                content_x0,
                icon_y0,
                palette.icon_fg,
                255,
            );

            // Right dual-row text block (left-aligned neatly beside the mouse icon)
            let right_x0 = content_x0 + icon_w + icon_gap;
            let text_y0 = stack_y0 + upper_h.saturating_sub(text_block_h) / 2;
            blit_alpha(
                &mut bgra, width, height, &lbl_alpha, lbl_w, lbl_h, right_x0, text_y0, label_fg,
                255,
            );

            let row2_y0 = text_y0 + lbl_h + row_gap;
            let dig_y0 = row2_y0 + row2_h.saturating_sub(dig_h) / 2;
            let pct_x0 = right_x0 + dig_w + pct_gap;
            let pct_y0 = dig_y0 + dig_h.saturating_sub(pct_h);
            blit_alpha(
                &mut bgra,
                width,
                height,
                &dig_alpha,
                dig_w,
                dig_h,
                right_x0,
                dig_y0,
                palette.digit_fg,
                255,
            );
            blit_alpha(
                &mut bgra,
                width,
                height,
                &pct_alpha,
                pct_w,
                pct_h,
                pct_x0,
                pct_y0,
                palette.percent_fg,
                255,
            );

            // Progress bar aligns closely with the icon-left -> text-right content width.
            let min_bw = scale_px(m.min_bar_w_logical, dpi).max(20) as usize;
            let bw = content_w.clamp(min_bw.min(inner_w), inner_w);
            let bx0 = sx0 + slot_w.saturating_sub(bw) / 2;
            let by0 = (stack_y0 + upper_h + bar_gap).min(height.saturating_sub(bar_box_h));
            (bw, bx0, by0)
        } else {
            // Compact: pure centered dual-row text (ultra space-saving).
            let (lbl_w, lbl_h, lbl_alpha) =
                rasterize_ui_text(&slot.short_name, m.label_pt, label_weight, dpi, inner_w);
            let max_digits_w = inner_w.saturating_sub(pct_w + pct_gap).max(12);
            let (dig_w, dig_h, dig_alpha) =
                rasterize_ui_text(&digits, m.digit_pt, digit_weight, dpi, max_digits_w);

            let row2_w = dig_w + pct_gap + pct_w;
            let row2_h = dig_h.max(pct_h);
            let stack_h = lbl_h + row_gap + row2_h + bar_gap + bar_box_h;
            let stack_y0 = height.saturating_sub(stack_h) / 2;

            let lbl_x0 = sx0 + slot_w.saturating_sub(lbl_w) / 2;
            blit_alpha(
                &mut bgra, width, height, &lbl_alpha, lbl_w, lbl_h, lbl_x0, stack_y0, label_fg, 255,
            );

            let row2_y0 = stack_y0 + lbl_h + row_gap;
            let dig_x0 = sx0 + slot_w.saturating_sub(row2_w) / 2;
            let dig_y0 = row2_y0 + row2_h.saturating_sub(dig_h) / 2;
            let pct_x0 = dig_x0 + dig_w + pct_gap;
            let pct_y0 = dig_y0 + dig_h.saturating_sub(pct_h);
            blit_alpha(
                &mut bgra,
                width,
                height,
                &dig_alpha,
                dig_w,
                dig_h,
                dig_x0,
                dig_y0,
                palette.digit_fg,
                255,
            );
            blit_alpha(
                &mut bgra,
                width,
                height,
                &pct_alpha,
                pct_w,
                pct_h,
                pct_x0,
                pct_y0,
                palette.percent_fg,
                255,
            );

            let bw = inner_w;
            let bx0 = sx0 + slot_w.saturating_sub(bw) / 2;
            let by0 = (row2_y0 + row2_h + bar_gap).min(height.saturating_sub(bar_box_h));
            (bw, bx0, by0)
        };

        // 4. Independent rounded micro progress bar (blue normal / green charging / red low / gray sleeping).
        let track_alpha = rasterize_pill_bar_alpha(bar_w, bar_box_h, bar_w as f32, pill_h_px);
        let (track_rgb, track_a) = palette.bar_track;
        blit_alpha(
            &mut bgra,
            width,
            height,
            &track_alpha,
            bar_w,
            bar_box_h,
            bar_x0,
            bar_y0,
            track_rgb,
            track_a,
        );

        if let (Some(pct), Some((fill_rgb, fill_a))) = (slot.visual.percent, palette.bar_fill) {
            let pct = pct.min(100);
            if pct > 0 {
                let fill_w_f = ((bar_w as f32) * (f32::from(pct) / 100.0)).max(pill_h_px);
                let fill_alpha = rasterize_pill_bar_alpha(bar_w, bar_box_h, fill_w_f, pill_h_px);
                blit_alpha(
                    &mut bgra,
                    width,
                    height,
                    &fill_alpha,
                    bar_w,
                    bar_box_h,
                    bar_x0,
                    bar_y0,
                    fill_rgb,
                    fill_a,
                );
            }
        }
    }

    WidgetSurface {
        width: width as i32,
        height: height as i32,
        bgra,
        slot_rects,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_widget_labels_and_scales_dpi() {
        assert_eq!(format_widget_label(Some(86)), "86%");
        assert_eq!(format_widget_label(Some(100)), "100%");
        assert_eq!(format_widget_label(Some(0)), "0%");
        assert_eq!(format_widget_label(None), "--%");

        assert_eq!(scale_px(54, 96), 54);
        assert_eq!(scale_px(54, 144), 81);
        assert_eq!(scale_px(54, 192), 108);
    }

    #[test]
    fn fluent_palette_distinguishes_primary_digits_secondary_percent_and_microbar() {
        let state_86 = IconVisualState {
            percent: Some(86),
            charging: false,
            sleeping: false,
        };
        let light = select_fluent_palette(state_86, true);
        assert_eq!(light.digit_fg, Rgb::new(0x1B, 0x1B, 0x1B));
        assert_eq!(light.percent_fg, Rgb::new(0x66, 0x66, 0x66));
        assert_eq!(light.bar_fill, Some((Rgb::new(0x00, 0x67, 0xC0), 255)));

        let dark = select_fluent_palette(state_86, false);
        assert_eq!(dark.digit_fg, Rgb::new(0xF3, 0xF3, 0xF3));
        assert_eq!(dark.percent_fg, Rgb::new(0xB0, 0xB0, 0xB0));
        assert_eq!(dark.bar_fill, Some((Rgb::new(0x4C, 0xC2, 0xFF), 255)));

        let chg_light = select_fluent_palette(
            IconVisualState {
                percent: Some(80),
                charging: true,
                sleeping: false,
            },
            true,
        );
        assert_eq!(chg_light.digit_fg, Rgb::new(0x10, 0x7C, 0x10));
        assert_eq!(chg_light.bar_fill, Some((Rgb::new(0x10, 0x7C, 0x10), 255)));

        let low_light = select_fluent_palette(
            IconVisualState {
                percent: Some(20),
                charging: false,
                sleeping: false,
            },
            true,
        );
        assert_eq!(low_light.digit_fg, Rgb::new(0xD1, 0x34, 0x38));
        assert_eq!(low_light.bar_fill, Some((Rgb::new(0xD1, 0x34, 0x38), 255)));
    }

    #[test]
    fn fluent_mouse_icon_and_thin_fallback_both_render_crisp_ink() {
        let (mw, mh, ma) = rasterize_fluent_mouse_icon(96);
        assert!(mw >= 6 && mh >= 10, "mouse icon too small: {mw}x{mh}");
        let ink = ma.iter().filter(|&&a| a > 96).count();
        assert!(ink >= 14, "mouse icon ink too sparse: {ink}");

        // Also verify 1.1px thin-line fallback with horizontal divider renders cleanly
        let fb = rasterize_thin_mouse_fallback_4x(10, 13);
        assert_eq!(fb.len(), 40 * 52);
        let fb_ink = fb.iter().filter(|&&a| a > 128).count();
        assert!(
            fb_ink > 250,
            "thin-line fallback mouse ink too sparse: {fb_ink}"
        );
    }

    #[test]
    fn renders_fluent_compact_widget_with_smaller_percent_microbar_and_subtle_hover() {
        let state_86 = IconVisualState {
            percent: Some(86),
            charging: false,
            sleeping: false,
        };
        let idle = render_widget_surface(state_86, 96, 48, false, false);
        assert!(
            (50..=58).contains(&idle.width),
            "86% logical width must stay 50..58px, got {}",
            idle.width
        );
        assert_eq!(idle.height, 40);

        // Verify Fluent blue micro progress bar pixels exist in the lower half of the widget
        let w = idle.width as usize;
        let h = idle.height as usize;
        let blue_bar_px = (h / 2..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let p = idle.bgra[y * w + x];
                let a = (p >> 24) & 0xFF;
                let r = (p >> 16) & 0xFF;
                let b = p & 0xFF;
                a > 120 && b > r + 40
            })
            .count();
        assert!(
            blue_bar_px >= 12,
            "expected visible Fluent blue micro progress bar pixels, got {blue_bar_px}"
        );

        // Subtle Win11 hover lift (dark ~8%, light ~4%), idle stays alpha == 1
        let hover_dark = render_widget_surface(state_86, 96, 48, false, true);
        assert_eq!(idle.bgra[2 * w + w / 2] >> 24, 1);
        let dark_hover_a = hover_dark.bgra[3 * w + w / 2] >> 24;
        assert!(
            (14..=32).contains(&dark_hover_a),
            "dark hover should be subtle (~8%), got alpha={dark_hover_a}"
        );

        let hover_light = render_widget_surface(state_86, 96, 48, true, true);
        let light_hover_a = hover_light.bgra[3 * w + w / 2] >> 24;
        assert!(
            (6..=20).contains(&light_hover_a),
            "light hover should be ultra-subtle (~4%), got alpha={light_hover_a}"
        );

        // 100% at 150% DPI fits compactly and cleanly
        let hi_100 = render_widget_surface(
            IconVisualState {
                percent: Some(100),
                charging: true,
                sleeping: false,
            },
            144,
            72,
            true,
            false,
        );
        assert!(
            (75..=94).contains(&hi_100.width),
            "150% DPI 100% width should stay compact, got {}",
            hi_100.width
        );
        assert_eq!(hi_100.height, 60);
        assert_eq!(hi_100.slot_rects, vec![(0, hi_100.width)]);
    }

    #[test]
    fn renders_multi_slot_dual_row_micro_capsules_with_independent_hover() {
        let slots = vec![
            WidgetSlot {
                device_key: "addr_112233".into(),
                short_name: "TenZ".into(),
                visual: IconVisualState {
                    percent: Some(85),
                    charging: false,
                    sleeping: false,
                },
                tooltip: "Pulsar TenZ 2.0: 85%".into(),
            },
            WidgetSlot {
                device_key: "36a7_a856".into(),
                short_name: "BXv2".into(),
                visual: IconVisualState {
                    percent: Some(64),
                    charging: false,
                    sleeping: true,
                },
                tooltip: "WLmouse Beast X V2: 64% (Sleeping)".into(),
            },
        ];

        // Unified single-device layout across all 3 size tiers at 96 DPI:
        // Compact = 46px (pure dual-row text), Standard = 64px (icon + dual-row micro-card),
        // Large = 76px (larger icon + bold dual-row micro-card + 2px bar).
        let s_compact =
            render_multi_widget_surface(&slots[..1], WidgetSize::Compact, 96, 48, false, None);
        let s_std =
            render_multi_widget_surface(&slots[..1], WidgetSize::Standard, 96, 48, false, None);
        let s_large =
            render_multi_widget_surface(&slots[..1], WidgetSize::Large, 96, 48, false, None);
        assert_eq!(s_compact.width, 46);
        assert_eq!(s_std.width, 64);
        assert_eq!(s_large.width, 76);
        assert_eq!(s_large.height, 42);
        assert_eq!(s_std.slot_rects, vec![(0, 64)]);

        // 2-slot layout: Compact (2*46+2=94), Standard (2*64+4=132), Large (2*76+5=157).
        let m_compact =
            render_multi_widget_surface(&slots, WidgetSize::Compact, 96, 48, false, Some(1));
        assert_eq!(m_compact.width, 94);
        assert_eq!(m_compact.slot_rects, vec![(0, 46), (48, 94)]);

        let m_std =
            render_multi_widget_surface(&slots, WidgetSize::Standard, 96, 48, false, Some(1));
        assert_eq!(m_std.width, 132);
        assert_eq!(m_std.slot_rects, vec![(0, 64), (68, 132)]);

        let m_large =
            render_multi_widget_surface(&slots, WidgetSize::Large, 96, 48, false, Some(1));
        assert_eq!(m_large.width, 157);
        assert_eq!(m_large.slot_rects, vec![(0, 76), (81, 157)]);

        // Compact stays alpha=1 idle; Standard/Large render a subtle resting Fluent micro-card
        // plate that lifts higher on hover for ONLY the hovered slot.
        let wc = m_compact.width as usize;
        assert_eq!(m_compact.bgra[2 * wc + 23] >> 24, 1);
        let compact_hover_a = m_compact.bgra[3 * wc + 70] >> 24;
        assert!(
            (14..=32).contains(&compact_hover_a),
            "expected compact slot 1 hover lift, got alpha={compact_hover_a}"
        );

        let ws = m_std.width as usize;
        let std_idle_a = m_std.bgra[3 * ws + 32] >> 24;
        let std_hover_a = m_std.bgra[3 * ws + 100] >> 24;
        assert!(
            std_idle_a >= 8 && std_hover_a > std_idle_a,
            "expected Standard micro-card resting plate ({std_idle_a}) < hover lift ({std_hover_a})"
        );

        // Verify Large tier at 150% DPI (144) scales cleanly without clipping
        let large_144 = render_multi_widget_surface(&slots, WidgetSize::Large, 144, 72, true, None);
        assert_eq!(large_144.width, 114 * 2 + 8);
        assert_eq!(large_144.height, 63);
    }

    #[test]
    fn fluent_gear_icon_and_win11_toggle_switch_render_smooth_premul_bgra() {
        for &dpi in &[96u32, 144u32] {
            let (gw, gh, alpha) = rasterize_fluent_gear_icon(13.0, 14, dpi);
            assert!(gw >= 10 && gh >= 10, "gear dims too small at {dpi} DPI");
            assert_eq!(alpha.len(), gw * gh);
            let strong = alpha.iter().filter(|&&a| a >= 140).count();
            let aa_edge = alpha.iter().filter(|&&a| (16..240).contains(&a)).count();
            assert!(strong >= 16, "gear missing ink at {dpi} DPI");
            assert!(
                aa_edge >= 8,
                "gear missing 4x anti-aliased edge pixels at {dpi} DPI"
            );
        }

        for &(w, h) in &[(36usize, 18usize), (54usize, 27usize)] {
            for light in [true, false] {
                for checked in [true, false] {
                    let bgra = render_toggle_switch_bgra(w, h, checked, false, light);
                    assert_eq!(bgra.len(), w * h);
                    let mut aa_pixels = 0usize;
                    for &p in &bgra {
                        let a = (p >> 24) & 0xFF;
                        let r = (p >> 16) & 0xFF;
                        let g = (p >> 8) & 0xFF;
                        let b = p & 0xFF;
                        assert!(
                            r <= a && g <= a && b <= a,
                            "premultiplied BGRA invariant violated: a={a} rgb=({r},{g},{b})"
                        );
                        if (16..240).contains(&a) {
                            aa_pixels += 1;
                        }
                    }
                    assert!(
                        aa_pixels >= 12,
                        "toggle switch ({w}x{h}, checked={checked}, light={light}) missing AA edges"
                    );
                    // Verify knob sits on right when ON and on left when OFF.
                    let cy = h / 2;
                    let left_px = bgra[cy * w + (h / 2)];
                    let right_px = bgra[cy * w + (w - h / 2)];
                    let left_a = left_px >> 24;
                    let right_a = right_px >> 24;
                    if checked {
                        assert_eq!(right_a, 255);
                        assert_eq!(left_a, 255);
                        assert_ne!(left_px, right_px, "ON knob must contrast with track");
                    } else {
                        assert!(left_a >= 240, "OFF knob must be solid on left");
                        assert!(right_a < 60, "OFF right track interior must stay subtle");
                    }
                }
            }
        }
    }
}
