//! Lazy-loaded, destroy-on-close Win11 Fluent Flyout detail panel.
//!
//! Zero idle footprint:
//! - Never pre-created at startup; created dynamically only when the user left-clicks the taskbar
//!   widget or tray icon, and immediately destroyed (`DestroyWindow`) on `WM_ACTIVATE(WA_INACTIVE)`
//!   or `Esc`, freeing all heap state and GDI handles immediately back to baseline (~1–2 MB RAM).
//! - All fonts/brushes/pens/bitmaps live strictly inside `WM_PAINT` via RAII guards (0 persistent GDI handles).

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FW_MEDIUM, FW_REGULAR, FW_SEMIBOLD,
    FillRect, GetMonitorInfoW, HDC, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, OUT_TT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RegCloseKey, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, IsWindow, LoadCursorW, PostMessageW, RegisterClassExW, SW_SHOW,
    SWP_NOACTIVATE, SetCursor, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::protocol::DriverInfo;
use crate::registry::ConnectionMode;
use crate::widget_render::scale_px;

/// Anti-reopen debounce window (ms) between `WA_INACTIVE` close and the triggering taskbar click.
pub const REOPEN_DEBOUNCE_MS: u64 = 180;

/// Logical flyout card width (at 96 DPI): widened to 352px so long titles like
/// `Pulsar TenZ 2.0 Mini Misty Blue` display cleanly on one line without ellipsis.
pub const FLYOUT_LOGICAL_WIDTH: i32 = 352;

/// Messages posted from the flyout window back to `TrayApp`.
pub const WM_FLYOUT_REFRESH: u32 = WM_APP + 6;
pub const WM_FLYOUT_CLOSED: u32 = WM_APP + 7;

const FLYOUT_CLASS_NAME: PCWSTR = w!("BatteryHubFluentFlyoutClass");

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

/// Visual tone for the connection badge pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Blue,
    Green,
    Muted,
}

/// Snapshot of one mouse displayed inside the flyout (created on demand, dropped on close).
#[derive(Clone, Debug)]
pub struct FlyoutCard {
    pub name: String,
    pub percent: Option<u8>,
    pub voltage_mv: Option<u16>,
    pub charging: bool,
    pub online: bool,
    pub connection: ConnectionMode,
    pub driver: Option<DriverInfo>,
}

/// Returns `true` when a left-click arrived within `REOPEN_DEBOUNCE_MS` of the flyout closing
/// (preventing a click on the widget meant to dismiss an open flyout from immediately reopening it).
pub fn should_suppress_reopen(now_ms: u64, last_closed_ms: u64) -> bool {
    last_closed_ms != 0 && now_ms.saturating_sub(last_closed_ms) < REOPEN_DEBOUNCE_MS
}

/// Formats local wall-clock time as `HH:MM` using Win32 `GetLocalTime`.
pub fn format_local_hhmm() -> String {
    let st = unsafe { GetLocalTime() };
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

/// Reads Windows `AppsUseLightTheme` from HKCU to match light/dark Win11 flyout surfaces.
pub fn is_apps_light_theme() -> bool {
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
            return true;
        }
        let mut val: u32 = 1;
        let mut size = size_of::<u32>() as u32;
        let ok = RegGetValueW(
            hkey,
            None,
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut val as *mut u32).cast()),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        !ok || val != 0
    }
}

/// Formats the connection badge label & tone (`2.4G`, `有线充电`, `有线`, `休眠缓存`).
pub fn format_connection_badge(
    online: bool,
    charging: bool,
    connection: ConnectionMode,
) -> (&'static str, BadgeTone) {
    if !online {
        return ("休眠缓存", BadgeTone::Muted);
    }
    if charging {
        return ("有线充电", BadgeTone::Green);
    }
    match connection {
        ConnectionMode::Wired => ("有线", BadgeTone::Blue),
        ConnectionMode::Wireless => ("2.4G", BadgeTone::Blue),
    }
}

fn format_sleep_compact(secs: u16) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} 分钟", secs / 60)
    } else {
        format!("{secs} 秒")
    }
}

/// Extracts compact `(key, value)` pairs from `DriverInfo` for the 2-column grid,
/// gracefully omitting unsupported (`None`) fields.
pub fn build_param_pairs(info: &DriverInfo) -> Vec<(&'static str, String)> {
    let mut pairs = Vec::with_capacity(7);

    if let Some(dpi) = info.active_dpi {
        let val = match (info.active_dpi_stage, info.dpi_stages.as_ref()) {
            (Some(stage), Some(all)) => format!("{dpi} (第 {stage}/{} 档)", all.len()),
            (Some(stage), None) => format!("{dpi} (第 {stage} 档)"),
            _ => dpi.to_string(),
        };
        pairs.push(("DPI", val));
    }
    if let Some(hz) = info.polling_rate_hz {
        pairs.push(("回报率", format!("{hz} Hz")));
    }
    if let Some(lod) = info.lod_mm {
        pairs.push(("LOD", format!("{lod:.1} mm")));
    }
    if let Some(secs) = info.sleep_secs {
        pairs.push(("休眠", format_sleep_compact(secs)));
    }
    if let Some(ms) = info.debounce_ms {
        pairs.push(("去抖", format!("{ms} ms")));
    }

    let mut sensor_flags = Vec::new();
    if let Some(ms) = info.motion_sync {
        sensor_flags.push(if ms { "MS开" } else { "MS关" });
    }
    if let Some(angle) = info.angle_snapping {
        sensor_flags.push(if angle { "直线开" } else { "直线关" });
    }
    if let Some(ripple) = info.ripple_control {
        sensor_flags.push(if ripple { "波纹开" } else { "波纹关" });
    }
    if !sensor_flags.is_empty() {
        pairs.push(("传感器", sensor_flags.join(" · ")));
    }

    let fw = match (
        info.mouse_firmware.as_deref(),
        info.dongle_firmware.as_deref(),
    ) {
        (Some(m), Some(d)) => Some(format!("{m} / {d}")),
        (Some(m), None) => Some(m.to_string()),
        (None, Some(d)) => Some(d.to_string()),
        (None, None) => None,
    };
    if let Some(fw_str) = fw {
        pairs.push(("固件", fw_str));
    }

    pairs
}

/// Computes `(left, top)` screen coordinates to anchor the flyout directly above `anchor`
/// (or below if taskbar is top-docked), clamped strictly inside the monitor's `work` area.
pub fn compute_flyout_position(
    anchor: RECT,
    work: RECT,
    width: i32,
    height: i32,
    dpi: u32,
) -> (i32, i32) {
    let margin = scale_px(10, dpi).max(6);
    let anchor_cx = (anchor.left + anchor.right) / 2;
    let min_x = work.left + margin;
    let max_x = (work.right - margin - width).max(min_x);
    let x = (anchor_cx - width / 2).clamp(min_x, max_x);

    let min_y = work.top + margin;
    let max_y = (work.bottom - margin - height).max(min_y);
    let above_y = anchor.top - margin - height;
    let y = if above_y >= min_y {
        above_y.min(max_y)
    } else {
        (anchor.bottom + margin).clamp(min_y, max_y)
    };
    (x, y)
}

#[derive(Clone, Debug)]
struct GridRow {
    left: (&'static str, String),
    right: Option<(&'static str, String)>,
    full_width: bool,
}

fn layout_param_rows(pairs: Vec<(&'static str, String)>) -> Vec<GridRow> {
    let mut normal = Vec::new();
    let mut wide = Vec::new();
    for p in pairs {
        if p.0 == "传感器" || p.1.chars().count() > 14 {
            wide.push(p);
        } else {
            normal.push(p);
        }
    }
    let mut rows = Vec::new();
    let mut it = normal.into_iter();
    while let Some(left) = it.next() {
        let right = it.next();
        rows.push(GridRow {
            left,
            right,
            full_width: false,
        });
    }
    for w in wide {
        rows.push(GridRow {
            left: w,
            right: None,
            full_width: true,
        });
    }
    rows
}

fn card_logical_height(card: &FlyoutCard) -> i32 {
    // Top pad (12) + name/pct row (24) + badge/mV row (20) + gap (8) + bar (5) + bottom pad (12) = 81
    let header = 81;
    if !card.online {
        // gap (10) + divider (1) + gap (9) + sleep message (18)
        return header + 38;
    }
    let pairs = card
        .driver
        .as_ref()
        .map(build_param_pairs)
        .unwrap_or_default();
    if pairs.is_empty() {
        return header + 34;
    }
    let rows = layout_param_rows(pairs);
    // gap (10) + divider (1) + gap (10) + rows * 32 - trailing 4
    header + 21 + (rows.len() as i32) * 32 - 4
}

fn compute_flyout_size(cards: &[FlyoutCard], dpi: u32) -> (i32, i32) {
    let logical_h = if cards.is_empty() {
        // top 12 + empty card 68 + gap 10 + footer 38
        128
    } else {
        let cards_sum: i32 = cards.iter().map(card_logical_height).sum();
        let gaps = (cards.len().saturating_sub(1) as i32) * 8;
        12 + cards_sum + gaps + 10 + 38
    };
    (
        scale_px(FLYOUT_LOGICAL_WIDTH, dpi),
        scale_px(logical_h.clamp(120, 620), dpi),
    )
}

#[inline]
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(((b as u32) << 16) | ((g as u32) << 8) | (r as u32))
}

struct FlyoutTheme {
    bg: COLORREF,
    card_bg: COLORREF,
    card_border: COLORREF,
    dwm_border: u32,
    divider: COLORREF,
    text_primary: COLORREF,
    text_secondary: COLORREF,
    accent_blue: COLORREF,
    accent_green: COLORREF,
    accent_red: COLORREF,
    badge_blue_bg: COLORREF,
    badge_green_bg: COLORREF,
    badge_muted_bg: COLORREF,
    bar_track: COLORREF,
    btn_bg: COLORREF,
    btn_hover_bg: COLORREF,
    btn_border: COLORREF,
}

fn flyout_theme(light: bool) -> FlyoutTheme {
    if light {
        FlyoutTheme {
            bg: rgb(0xF3, 0xF3, 0xF3),
            card_bg: rgb(0xFF, 0xFF, 0xFF),
            card_border: rgb(0xE5, 0xE5, 0xE5),
            dwm_border: rgb(0xDC, 0xDC, 0xDC).0,
            divider: rgb(0xEE, 0xEE, 0xEE),
            text_primary: rgb(0x1B, 0x1B, 0x1B),
            text_secondary: rgb(0x66, 0x66, 0x66),
            accent_blue: rgb(0x00, 0x67, 0xC0),
            accent_green: rgb(0x10, 0x7C, 0x10),
            accent_red: rgb(0xD1, 0x34, 0x38),
            badge_blue_bg: rgb(0xEB, 0xF4, 0xFC),
            badge_green_bg: rgb(0xE7, 0xF6, 0xEA),
            badge_muted_bg: rgb(0xF0, 0xF0, 0xF0),
            bar_track: rgb(0xE8, 0xE8, 0xE8),
            btn_bg: rgb(0xFF, 0xFF, 0xFF),
            btn_hover_bg: rgb(0xF2, 0xF2, 0xF2),
            btn_border: rgb(0xD8, 0xD8, 0xD8),
        }
    } else {
        FlyoutTheme {
            bg: rgb(0x20, 0x20, 0x20),
            card_bg: rgb(0x2B, 0x2B, 0x2B),
            card_border: rgb(0x3A, 0x3A, 0x3A),
            dwm_border: rgb(0x3E, 0x3E, 0x3E).0,
            divider: rgb(0x36, 0x36, 0x36),
            text_primary: rgb(0xF3, 0xF3, 0xF3),
            text_secondary: rgb(0xA6, 0xA6, 0xA6),
            accent_blue: rgb(0x4C, 0xC2, 0xFF),
            accent_green: rgb(0x28, 0xA7, 0x45),
            accent_red: rgb(0xEB, 0x57, 0x57),
            badge_blue_bg: rgb(0x1C, 0x34, 0x48),
            badge_green_bg: rgb(0x1B, 0x3A, 0x24),
            badge_muted_bg: rgb(0x35, 0x35, 0x35),
            bar_track: rgb(0x3E, 0x3E, 0x3E),
            btn_bg: rgb(0x2F, 0x2F, 0x2F),
            btn_hover_bg: rgb(0x3B, 0x3B, 0x3B),
            btn_border: rgb(0x48, 0x48, 0x48),
        }
    }
}

struct FlyoutState {
    owner_hwnd: HWND,
    anchor: RECT,
    dpi: u32,
    light: bool,
    cards: Vec<FlyoutCard>,
    updated_hhmm: String,
    refresh_btn_rect: RECT,
    refresh_hovered: bool,
}

fn make_cleartype_font(height_px: i32, weight: i32) -> OwnedGdiObj {
    let font = unsafe {
        CreateFontW(
            -height_px.max(9),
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
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI Variable Text"),
        )
    };
    OwnedGdiObj(HGDIOBJ(font.0))
}

fn draw_str(
    hdc: HDC,
    text: &str,
    rc: &mut RECT,
    color: COLORREF,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        SetTextColor(hdc, color);
        DrawTextW(hdc, &mut wide, rc, flags | DT_NOPREFIX);
    }
}

fn draw_round_box(hdc: HDC, rc: RECT, radius: i32, fill: COLORREF, border: COLORREF) {
    unsafe {
        let brush = OwnedGdiObj(HGDIOBJ(CreateSolidBrush(fill).0));
        let pen = OwnedGdiObj(HGDIOBJ(CreatePen(PS_SOLID, 1, border).0));
        let old_b = SelectObject(hdc, brush.0);
        let old_p = SelectObject(hdc, pen.0);
        let _ = RoundRect(
            hdc,
            rc.left,
            rc.top,
            rc.right,
            rc.bottom,
            radius * 2,
            radius * 2,
        );
        SelectObject(hdc, old_b);
        SelectObject(hdc, old_p);
    }
}

fn paint_flyout(hwnd: HWND, state: &mut FlyoutState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.0.is_null() {
        return;
    }

    let mut client = RECT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client);
    }
    let w = (client.right - client.left).max(1);
    let h = (client.bottom - client.top).max(1);
    let dpi = state.dpi;
    let s = |v: i32| scale_px(v, dpi);
    let th = flyout_theme(state.light);

    unsafe {
        let mem = OwnedDc(CreateCompatibleDC(Some(hdc)));
        let bmp = OwnedGdiObj(HGDIOBJ(CreateCompatibleBitmap(hdc, w, h).0));
        let old_bmp = SelectObject(mem.0, bmp.0);
        SetBkMode(mem.0, TRANSPARENT);

        // Outer window surface
        let bg_brush = OwnedGdiObj(HGDIOBJ(CreateSolidBrush(th.bg).0));
        let _ = FillRect(
            mem.0,
            &client,
            windows::Win32::Graphics::Gdi::HBRUSH(bg_brush.0.0),
        );

        // Create ClearType fonts strictly for this paint pass (0 persistent GDI handles!)
        let f_title = make_cleartype_font(s(14), FW_SEMIBOLD.0 as i32);
        let f_pct = make_cleartype_font(s(20), FW_SEMIBOLD.0 as i32);
        let f_sub = make_cleartype_font(s(11), FW_REGULAR.0 as i32);
        let f_badge = make_cleartype_font(s(11), FW_MEDIUM.0 as i32);
        let f_key = make_cleartype_font(s(11), FW_REGULAR.0 as i32);
        let f_val = make_cleartype_font(s(12), FW_MEDIUM.0 as i32);

        let pad_x = s(12);
        let mut y = s(12);

        if state.cards.is_empty() {
            let card_rc = RECT {
                left: pad_x,
                top: y,
                right: w - pad_x,
                bottom: y + s(68),
            };
            draw_round_box(mem.0, card_rc, s(6), th.card_bg, th.card_border);
            let old_f = SelectObject(mem.0, f_val.0);
            let mut trc = card_rc;
            draw_str(
                mem.0,
                "未检测到已连接的白名单无线鼠标",
                &mut trc,
                th.text_secondary,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(mem.0, old_f);
        } else {
            for card in &state.cards {
                let ch = s(card_logical_height(card));
                let card_rc = RECT {
                    left: pad_x,
                    top: y,
                    right: w - pad_x,
                    bottom: y + ch,
                };
                draw_round_box(mem.0, card_rc, s(7), th.card_bg, th.card_border);

                let ix0 = card_rc.left + s(14);
                let ix1 = card_rc.right - s(14);
                let mut cy = card_rc.top + s(12);

                // Row 1: Model name (left) + Big percentage (right)
                let pct_color = match (card.percent, card.online, card.charging) {
                    (Some(_), true, true) => th.accent_green,
                    (Some(p), true, false) if p <= 20 => th.accent_red,
                    (Some(_), true, false) => th.text_primary,
                    _ => th.text_secondary,
                };
                let pct_text = match card.percent {
                    Some(p) => format!("{p}%"),
                    None => "--%".to_string(),
                };
                let pct_col_w = s(56);
                let old_f = SelectObject(mem.0, f_title.0);
                let mut name_rc = RECT {
                    left: ix0,
                    top: cy,
                    right: ix1 - pct_col_w,
                    bottom: cy + s(24),
                };
                draw_str(
                    mem.0,
                    &card.name,
                    &mut name_rc,
                    th.text_primary,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                SelectObject(mem.0, f_pct.0);
                let mut pct_rc = RECT {
                    left: ix1 - pct_col_w,
                    top: cy - s(1),
                    right: ix1,
                    bottom: cy + s(25),
                };
                draw_str(
                    mem.0,
                    &pct_text,
                    &mut pct_rc,
                    pct_color,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
                );
                cy += s(24);

                // Row 2: Connection badge pill (left) + Voltage mV (right)
                let (badge_txt, badge_tone) =
                    format_connection_badge(card.online, card.charging, card.connection);
                let (badge_bg, badge_fg) = match badge_tone {
                    BadgeTone::Blue => (th.badge_blue_bg, th.accent_blue),
                    BadgeTone::Green => (th.badge_green_bg, th.accent_green),
                    BadgeTone::Muted => (th.badge_muted_bg, th.text_secondary),
                };
                let badge_w = s(if badge_txt.chars().count() <= 3 {
                    40
                } else {
                    58
                });
                let badge_rc = RECT {
                    left: ix0,
                    top: cy + s(1),
                    right: ix0 + badge_w,
                    bottom: cy + s(19),
                };
                draw_round_box(mem.0, badge_rc, s(4), badge_bg, badge_bg);
                SelectObject(mem.0, f_badge.0);
                let mut btr = badge_rc;
                draw_str(
                    mem.0,
                    badge_txt,
                    &mut btr,
                    badge_fg,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );

                if let Some(mv) = card.voltage_mv {
                    SelectObject(mem.0, f_sub.0);
                    let mut mv_rc = RECT {
                        left: badge_rc.right + s(6),
                        top: cy,
                        right: ix1,
                        bottom: cy + s(20),
                    };
                    draw_str(
                        mem.0,
                        &format!("{mv} mV"),
                        &mut mv_rc,
                        th.text_secondary,
                        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
                    );
                }
                cy += s(20) + s(8);

                // Row 3: Rounded 5px progress bar
                let bar_h = s(5).max(4);
                let bar_rc = RECT {
                    left: ix0,
                    top: cy,
                    right: ix1,
                    bottom: cy + bar_h,
                };
                draw_round_box(mem.0, bar_rc, bar_h / 2, th.bar_track, th.bar_track);
                if let Some(p) = card.percent
                    && p > 0
                {
                    let fill_c = if !card.online {
                        th.text_secondary
                    } else if card.charging {
                        th.accent_green
                    } else if p <= 20 {
                        th.accent_red
                    } else {
                        th.accent_blue
                    };
                    let fw = (((ix1 - ix0) * i32::from(p.min(100)) + 50) / 100).max(bar_h);
                    let fill_rc = RECT {
                        left: ix0,
                        top: cy,
                        right: (ix0 + fw).min(ix1),
                        bottom: cy + bar_h,
                    };
                    draw_round_box(mem.0, fill_rc, bar_h / 2, fill_c, fill_c);
                }
                cy += bar_h + s(10);

                // Subtle card divider
                let div_brush = OwnedGdiObj(HGDIOBJ(CreateSolidBrush(th.divider).0));
                let div_rc = RECT {
                    left: ix0,
                    top: cy,
                    right: ix1,
                    bottom: cy + 1,
                };
                let _ = FillRect(
                    mem.0,
                    &div_rc,
                    windows::Win32::Graphics::Gdi::HBRUSH(div_brush.0.0),
                );
                cy += s(10);

                if !card.online {
                    SelectObject(mem.0, f_sub.0);
                    let mut slp_rc = RECT {
                        left: ix0,
                        top: cy,
                        right: ix1,
                        bottom: cy + s(18),
                    };
                    draw_str(
                        mem.0,
                        "休眠中，唤醒后可查详参",
                        &mut slp_rc,
                        th.text_secondary,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                    );
                } else {
                    let pairs = card
                        .driver
                        .as_ref()
                        .map(build_param_pairs)
                        .unwrap_or_default();
                    if pairs.is_empty() {
                        SelectObject(mem.0, f_sub.0);
                        let mut no_rc = RECT {
                            left: ix0,
                            top: cy,
                            right: ix1,
                            bottom: cy + s(18),
                        };
                        draw_str(
                            mem.0,
                            "当前固件仅提供电量监测",
                            &mut no_rc,
                            th.text_secondary,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                        );
                    } else {
                        let rows = layout_param_rows(pairs);
                        let col_gap = s(10);
                        let col_w = ((ix1 - ix0) - col_gap) / 2;
                        for row in rows {
                            let left_x1 = if row.full_width { ix1 } else { ix0 + col_w };
                            SelectObject(mem.0, f_key.0);
                            let mut kr = RECT {
                                left: ix0,
                                top: cy,
                                right: left_x1,
                                bottom: cy + s(13),
                            };
                            draw_str(
                                mem.0,
                                row.left.0,
                                &mut kr,
                                th.text_secondary,
                                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                            );
                            SelectObject(mem.0, f_val.0);
                            let mut vr = RECT {
                                left: ix0,
                                top: cy + s(13),
                                right: left_x1,
                                bottom: cy + s(29),
                            };
                            draw_str(
                                mem.0,
                                &row.left.1,
                                &mut vr,
                                th.text_primary,
                                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                            );

                            if let Some((rk, rv)) = row.right {
                                let rx0 = ix0 + col_w + col_gap;
                                SelectObject(mem.0, f_key.0);
                                let mut rkr = RECT {
                                    left: rx0,
                                    top: cy,
                                    right: ix1,
                                    bottom: cy + s(13),
                                };
                                draw_str(
                                    mem.0,
                                    rk,
                                    &mut rkr,
                                    th.text_secondary,
                                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                                );
                                SelectObject(mem.0, f_val.0);
                                let mut rvr = RECT {
                                    left: rx0,
                                    top: cy + s(13),
                                    right: ix1,
                                    bottom: cy + s(29),
                                };
                                draw_str(
                                    mem.0,
                                    &rv,
                                    &mut rvr,
                                    th.text_primary,
                                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                                );
                            }
                            cy += s(32);
                        }
                    }
                }

                SelectObject(mem.0, old_f);
                y += ch + s(8);
            }
        }

        // Bottom status footer bar
        let footer_top = h - s(38);
        let div_brush = OwnedGdiObj(HGDIOBJ(CreateSolidBrush(th.divider).0));
        let fdiv_rc = RECT {
            left: 0,
            top: footer_top,
            right: w,
            bottom: footer_top + 1,
        };
        let _ = FillRect(
            mem.0,
            &fdiv_rc,
            windows::Win32::Graphics::Gdi::HBRUSH(div_brush.0.0),
        );

        let btn_w = s(54);
        let btn_h = s(24);
        let btn_rc = RECT {
            left: w - pad_x - btn_w,
            top: footer_top + (s(38) - btn_h) / 2,
            right: w - pad_x,
            bottom: footer_top + (s(38) - btn_h) / 2 + btn_h,
        };
        state.refresh_btn_rect = btn_rc;

        let old_f = SelectObject(mem.0, f_sub.0);
        let mut time_rc = RECT {
            left: pad_x,
            top: footer_top + 1,
            right: btn_rc.left - s(8),
            bottom: h,
        };
        draw_str(
            mem.0,
            &format!("上次刷新 {}", state.updated_hhmm),
            &mut time_rc,
            th.text_secondary,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let btn_fill = if state.refresh_hovered {
            th.btn_hover_bg
        } else {
            th.btn_bg
        };
        draw_round_box(mem.0, btn_rc, s(4), btn_fill, th.btn_border);
        SelectObject(mem.0, f_badge.0);
        let mut btn_trc = btn_rc;
        draw_str(
            mem.0,
            "刷新",
            &mut btn_trc,
            th.text_primary,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(mem.0, old_f);

        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem.0), 0, 0, SRCCOPY);
        SelectObject(mem.0, old_bmp);
    }

    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}

fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

fn register_flyout_class() {
    static REG: Once = Once::new();
    REG.call_once(|| unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)
            .map(HINSTANCE::from)
            .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(flyout_wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: FLYOUT_CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

fn work_area_for_anchor(anchor: RECT) -> RECT {
    unsafe {
        let pt = POINT {
            x: (anchor.left + anchor.right) / 2,
            y: (anchor.top + anchor.bottom) / 2,
        };
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        }
    }
}

/// Dynamically creates and displays the Win11 Fluent flyout anchored above `anchor`.
/// The window destroys itself on blur (`WA_INACTIVE`) or `Esc`, freeing all resources.
pub fn open_flyout(
    owner_hwnd: HWND,
    anchor: RECT,
    cards: Vec<FlyoutCard>,
    updated_hhmm: String,
) -> Option<HWND> {
    register_flyout_class();
    let light = is_apps_light_theme();
    let hinst: HINSTANCE = unsafe {
        GetModuleHandleW(None)
            .map(HINSTANCE::from)
            .unwrap_or_default()
    };

    let state = Box::new(FlyoutState {
        owner_hwnd,
        anchor,
        dpi: 96,
        light,
        cards,
        updated_hhmm,
        refresh_btn_rect: RECT::default(),
        refresh_hovered: false,
    });
    let state_ptr = Box::into_raw(state);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            FLYOUT_CLASS_NAME,
            w!("BatteryHub"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(owner_hwnd),
            None,
            Some(hinst),
            Some(state_ptr as *const c_void),
        )
    };
    let Ok(hwnd) = hwnd else {
        unsafe {
            let _ = Box::from_raw(state_ptr);
        }
        return None;
    };

    unsafe {
        let st = &mut *state_ptr;
        let d = GetDpiForWindow(hwnd);
        st.dpi = if d > 0 { d } else { GetDpiForSystem().max(96) };

        // Apply authentic Win11 rounded corners + subtle native DWM border.
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let th = flyout_theme(st.light);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&th.dwm_border as *const u32).cast(),
            size_of::<u32>() as u32,
        );

        let (fw, fh) = compute_flyout_size(&st.cards, st.dpi);
        let work = work_area_for_anchor(st.anchor);
        let (fx, fy) = compute_flyout_position(st.anchor, work, fw, fh, st.dpi);

        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), fx, fy, fw, fh, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    Some(hwnd)
}

/// Updates an already-open flyout in place (used when clicking the footer `刷新` button).
pub fn update_flyout(hwnd: HWND, cards: Vec<FlyoutCard>, updated_hhmm: String) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        st.cards = cards;
        st.updated_hhmm = updated_hhmm;
        st.light = is_apps_light_theme();
        let (fw, fh) = compute_flyout_size(&st.cards, st.dpi);
        let work = work_area_for_anchor(st.anchor);
        let (fx, fy) = compute_flyout_position(st.anchor, work, fw, fh, st.dpi);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), fx, fy, fw, fh, SWP_NOACTIVATE);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Immediately closes and destroys the flyout window if open.
pub fn close_flyout(hwnd: HWND) {
    if !hwnd.0.is_null() && unsafe { IsWindow(Some(hwnd)).as_bool() } {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

unsafe extern "system" fn flyout_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe {
            &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let st = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_flyout(hwnd, st);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let over = pt_in_rect(st.refresh_btn_rect, x, y);
            if over != st.refresh_hovered {
                st.refresh_hovered = over;
                if over {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), Some(&st.refresh_btn_rect), false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if st.refresh_hovered {
                st.refresh_hovered = false;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), Some(&st.refresh_btn_rect), false);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if st.refresh_hovered {
                unsafe {
                    if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(Some(hand));
                        return LRESULT(1);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if pt_in_rect(st.refresh_btn_rect, x, y) && !st.owner_hwnd.0.is_null() {
                unsafe {
                    let _ =
                        PostMessageW(Some(st.owner_hwnd), WM_FLYOUT_REFRESH, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if !st.owner_hwnd.0.is_null() {
                unsafe {
                    let _ =
                        PostMessageW(Some(st.owner_hwnd), WM_FLYOUT_CLOSED, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = Box::from_raw(ptr);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_reopen_within_debounce_window() {
        assert!(!should_suppress_reopen(5000, 0)); // never closed before
        assert!(should_suppress_reopen(5050, 5000)); // 50ms -> suppress
        assert!(should_suppress_reopen(5179, 5000)); // 179ms -> suppress
        assert!(!should_suppress_reopen(5180, 5000)); // 180ms -> allow reopen
        assert!(!should_suppress_reopen(8000, 5000));
    }

    #[test]
    fn formats_badges_and_driver_param_grid_cleanly() {
        assert_eq!(
            format_connection_badge(true, false, ConnectionMode::Wireless),
            ("2.4G", BadgeTone::Blue)
        );
        assert_eq!(
            format_connection_badge(true, true, ConnectionMode::Wired),
            ("有线充电", BadgeTone::Green)
        );
        assert_eq!(
            format_connection_badge(false, false, ConnectionMode::Wireless),
            ("休眠缓存", BadgeTone::Muted)
        );

        let info = DriverInfo {
            detected_model: Some("Pulsar TenZ 2.0 Mini Misty Blue"),
            active_dpi: Some(1600),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 1600, 3200, 6400]),
            polling_rate_hz: Some(2000),
            lod_mm: Some(0.7),
            sleep_secs: Some(300),
            debounce_ms: Some(2),
            motion_sync: Some(true),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            active_profile: Some(1),
            mouse_firmware: Some("v5.09".into()),
            dongle_firmware: Some("v5.08".into()),
        };
        let pairs = build_param_pairs(&info);
        assert!(
            pairs
                .iter()
                .any(|(k, v)| *k == "DPI" && v == "1600 (第 2/4 档)")
        );
        assert!(pairs.iter().any(|(k, v)| *k == "回报率" && v == "2000 Hz"));
        assert!(pairs.iter().any(|(k, v)| *k == "LOD" && v == "0.7 mm"));
        assert!(pairs.iter().any(|(k, v)| *k == "休眠" && v == "5 分钟"));
        assert!(pairs.iter().any(|(k, v)| *k == "去抖" && v == "2 ms"));
        assert!(
            pairs
                .iter()
                .any(|(k, v)| *k == "传感器" && v == "MS开 · 直线关 · 波纹关")
        );
        assert!(
            pairs
                .iter()
                .any(|(k, v)| *k == "固件" && v == "v5.09 / v5.08")
        );

        // Unsupported fields are gracefully omitted
        let minimal = DriverInfo {
            polling_rate_hz: Some(1000),
            ..Default::default()
        };
        assert_eq!(
            build_param_pairs(&minimal),
            vec![("回报率", "1000 Hz".to_string())]
        );
    }

    #[test]
    fn anchors_flyout_above_widget_and_clamps_to_work_area() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        // Widget near bottom-right of 1920x1080 screen
        let anchor = RECT {
            left: 1620,
            top: 1036,
            right: 1676,
            bottom: 1076,
        };
        let (x, y) = compute_flyout_position(anchor, work, FLYOUT_LOGICAL_WIDTH, 220, 96);
        // Centered at 1648 -> 1648 - 176 = 1472 (fits inside right margin 1920 - 10 - 352 = 1558)
        assert_eq!(x, 1472);
        // Directly above anchor: 1036 - 10 - 220 = 806 (clamped <= work.bottom - 10 - 220 = 802)
        assert_eq!(y, 802);

        // Anchor very close to right edge -> clamps to right margin
        let right_anchor = RECT {
            left: 1860,
            top: 1036,
            right: 1910,
            bottom: 1076,
        };
        let (rx, _) = compute_flyout_position(right_anchor, work, FLYOUT_LOGICAL_WIDTH, 220, 96);
        assert_eq!(rx, 1920 - 10 - FLYOUT_LOGICAL_WIDTH);

        // Top-docked taskbar -> flips cleanly below anchor
        let top_work = RECT {
            left: 0,
            top: 48,
            right: 1920,
            bottom: 1080,
        };
        let top_anchor = RECT {
            left: 1620,
            top: 4,
            right: 1676,
            bottom: 44,
        };
        let (_, ty) = compute_flyout_position(top_anchor, top_work, FLYOUT_LOGICAL_WIDTH, 220, 96);
        assert_eq!(ty, 48 + 10);
    }

    #[test]
    fn long_model_title_fits_without_ellipsis_at_96_and_144_dpi() {
        use windows::Win32::Foundation::SIZE;
        use windows::Win32::Graphics::Gdi::GetTextExtentPoint32W;

        let title: Vec<u16> = "Pulsar TenZ 2.0 Mini Misty Blue".encode_utf16().collect();
        for &dpi in &[96u32, 144u32] {
            let s = |v: i32| scale_px(v, dpi);
            let avail_w = s(FLYOUT_LOGICAL_WIDTH) - s(12) * 2 - s(14) * 2 - s(56);
            unsafe {
                let dc = OwnedDc(CreateCompatibleDC(None));
                let font = make_cleartype_font(s(14), FW_SEMIBOLD.0 as i32);
                let old = SelectObject(dc.0, font.0);
                let mut sz = SIZE::default();
                assert!(GetTextExtentPoint32W(dc.0, &title, &mut sz).as_bool());
                SelectObject(dc.0, old);
                assert!(
                    sz.cx <= avail_w,
                    "title width {}px exceeds available {}px at {} DPI",
                    sz.cx,
                    avail_w,
                    dpi
                );
            }
        }
    }
}
