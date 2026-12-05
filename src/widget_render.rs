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
    DrawTextW, FF_SWISS, FW_MEDIUM, FW_REGULAR, GGI_MARK_NONEXISTING_GLYPHS, GdiFlush,
    GetGlyphIndicesW, GetTextFaceW, HDC, HGDIOBJ, OUT_TT_PRECIS, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::core::{PCWSTR, w};

use crate::icon::{IconVisualState, Rgb, SUPERSAMPLE_SCALE, downsample_4x_box, find_ink_bounds};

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

/// Rendered premultiplied BGRA surface ready for `UpdateLayeredWindow`.
#[derive(Clone, Debug)]
pub struct WidgetSurface {
    pub width: i32,
    pub height: i32,
    pub bgra: Vec<u32>,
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
            bar_fill: Some((fluent_blue, 145)),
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
    let sw = (max_hi_w * 2).max(160);
    let sh = (cur_h as usize * 2).max(112);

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
/// `Segoe MDL2 Assets` `\u{E962}`, or our 1.1px thin-line SDF mouse with button divider.
pub fn rasterize_fluent_mouse_icon(dpi: u32) -> (usize, usize, Vec<u8>) {
    let icon_h_4x = (scale_px_f(14.5, dpi) * SUPERSAMPLE_SCALE as f32).round() as i32;
    let max_w_px = scale_px(13, dpi).max(10) as usize;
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

    let fb_w = scale_px(10, dpi).max(8) as usize;
    let fb_h = scale_px(13, dpi).max(11) as usize;
    let hi = rasterize_thin_mouse_fallback_4x(fb_w, fb_h);
    let lo = downsample_4x_box(&hi, fb_w * SUPERSAMPLE_SCALE, fb_h * SUPERSAMPLE_SCALE);
    (fb_w, fb_h, lo)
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

/// Renders the complete compact Win11 Fluent `[🖱️ 86%]` taskbar widget with micro progress bar
/// into a premultiplied BGRA surface for `UpdateLayeredWindow(..., ULW_ALPHA)`.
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
    }
}
