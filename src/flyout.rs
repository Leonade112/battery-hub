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

use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, CreatePen, CreateRectRgn, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, ETO_CLIPPED, EndPaint, ExtTextOutW, FF_SWISS, FW_MEDIUM, FW_REGULAR,
    FW_SEMIBOLD, FillRect, GdiAlphaBlend, GdiFlush, GetMonitorInfoW, GetTextExtentPoint32W,
    GetTextMetricsW, HDC, HGDIOBJ, HRGN, InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, MoveToEx, OUT_TT_PRECIS, PAINTSTRUCT, PS_SOLID, RoundRect,
    SRCCOPY, ScreenToClient, SelectClipRgn, SelectObject, SetBkColor, SetBkMode, SetTextColor,
    TEXTMETRICW, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RegCloseKey, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETSEL, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_ESCAPE, VK_RETURN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DLGC_WANTALLKEYS, DefWindowProcW, DestroyWindow,
    ES_AUTOHSCROLL, ES_CENTER, ES_NUMBER, GWLP_USERDATA, GWLP_WNDPROC, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetWindowLongPtrW, GetWindowTextW, HWND_TOPMOST, IDC_ARROW, IDC_HAND,
    IsChild, IsWindow, KillTimer, LoadCursorW, MoveWindow, PostMessageW, RegisterClassExW, SW_HIDE,
    SW_SHOW, SW_SHOWNA, SWP_NOACTIVATE, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, WA_INACTIVE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_ERASEBKGND, WM_GETDLGCODE, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS,
    WM_SETFONT, WM_TIMER, WNDCLASSEXW, WNDPROC, WS_CHILD, WS_CLIPCHILDREN, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::i18n::{self, Lang};
use crate::protocol::{
    DriverInfo, PerfLockReason, ReadOnlyNotice, WriteCaps, WriteParam, align_dpi_for_device,
    step_dpi_for_device,
};
use crate::registry::{ConnectionMode, ProtocolKind, SensorKind};
use crate::settings::{DisplayMode, WidgetSize};
use crate::widget_render::{rasterize_fluent_gear_icon, render_toggle_switch_bgra, scale_px};

/// Anti-reopen debounce window (ms) between `WA_INACTIVE` close and the triggering taskbar click.
pub const REOPEN_DEBOUNCE_MS: u64 = 180;

/// Logical flyout card width (at 96 DPI): widened to 352px so long titles like
/// `Pulsar TenZ 2.0 Mini Misty Blue` display cleanly on one line without ellipsis.
pub const FLYOUT_LOGICAL_WIDTH: i32 = 352;

// Logical vertical typography/spacing constants (at 96 DPI), shared between size calculation and painting.
const CARD_HEADER_H: i32 = 83;
const PARAM_KEY_H: i32 = 16;
const PARAM_KEY_VAL_GAP: i32 = 2;
const PARAM_VAL_H: i32 = 19;
const PARAM_ROW_GAP: i32 = 4;
const PARAM_ROW_STRIDE: i32 = PARAM_KEY_H + PARAM_KEY_VAL_GAP + PARAM_VAL_H + PARAM_ROW_GAP;
const FOOTER_H: i32 = 40;
const SETTINGS_FOOTER_H: i32 = 30;
const FOOTER_BTN_H: i32 = 26;
const DRAWER_TOP_GAP: i32 = 2;
const DRAWER_BOT_GAP: i32 = 6;
const DRAWER_PAD_TOP: i32 = 8;
const DRAWER_PAD_BOT: i32 = 8;
const DRAWER_INSET_X: i32 = 8;
const PILL_H: i32 = 26;
const PILL_GAP_X: i32 = 5;
const PILL_GAP_Y: i32 = 6;
const DRAWER_HINT_GAP: i32 = 5;
const DRAWER_HINT_H: i32 = 15;

// Optical font heights (at 96 DPI): every ASCII/Latin/digit run uses Segoe UI Variable Text at
// one unified size across both ZH & EN modes; only CJK ideograph/punctuation runs use Microsoft
// YaHei UI at -2px so optical cap height matches cleanly without shrinking embedded numbers/letters.
const TITLE_CJK_PX: i32 = 12;
const TITLE_LATIN_PX: i32 = 14;
const SUB_CJK_PX: i32 = 11;
const SUB_LATIN_PX: i32 = 13;
const BADGE_CJK_PX: i32 = 11;
const BADGE_LATIN_PX: i32 = 13;
const KEY_CJK_PX: i32 = 11;
const KEY_LATIN_PX: i32 = 13;
const VAL_CJK_PX: i32 = 12;
const VAL_LATIN_PX: i32 = 14;
const PILL_CJK_PX: i32 = 11;
const PILL_LATIN_PX: i32 = 12;
const EDIT_LATIN_PX: i32 = 13;

/// Messages posted from the flyout window back to `TrayApp`.
pub const WM_FLYOUT_REFRESH: u32 = WM_APP + 6;
pub const WM_FLYOUT_CLOSED: u32 = WM_APP + 7;
pub const WM_FLYOUT_TOGGLE_LANG: u32 = WM_APP + 8;
pub const WM_FLYOUT_WRITE: u32 = WM_APP + 9;
const WM_FLYOUT_SUBMIT_DPI: u32 = WM_APP + 10;
pub const WM_FLYOUT_PREF_CHANGE: u32 = WM_APP + 13;
const TIMER_FEEDBACK_ID: usize = 9001;
const TIMER_DPI_REPEAT_ID: usize = 9002;
const TIMER_DPI_DEBOUNCE_ID: usize = 9003;
const FEEDBACK_CLEAR_MS: u32 = 2200;
const DPI_REPEAT_INITIAL_MS: u32 = 350;
const DPI_REPEAT_INTERVAL_MS: u32 = 75;
const DPI_COMMIT_DEBOUNCE_MS: u32 = 250;

/// Logical parameter kind displayed in the flyout 2-column grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    Dpi,
    Polling,
    Lod,
    Sleep,
    Debounce,
    Turbo20k,
    Sensor,
    Firmware,
}

/// Identifies which card and parameter drawer is currently expanded (at most one at a time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExpandedSection {
    card_idx: usize,
    kind: ParamKind,
}

/// Active page rendered inside the single-window Win11 Fluent Flyout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlyoutView {
    #[default]
    Devices,
    Settings,
}

/// Snapshot of user preferences displayed & edited inside the Flyout Settings view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlyoutPrefs {
    pub display_mode: DisplayMode,
    pub widget_size: WidgetSize,
    pub poll_interval_mins: u32,
    pub language: Lang,
    pub show_sleeping: bool,
    pub autostart: bool,
}

/// Preference mutation emitted from the Flyout Settings view back to `TrayApp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefAction {
    DisplayMode(DisplayMode),
    WidgetSize(WidgetSize),
    PollInterval(u32),
    Language(Lang),
    ToggleShowSleeping,
    ToggleAutostart,
}

/// One clickable hit target inside the flyout client area (rebuilt on paint/layout).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HitAction {
    ToggleSection(usize, ParamKind),
    Write(usize, WriteParam),
    DpiStep(usize, i32),
    DpiSubmit(usize),
    SwitchView(FlyoutView),
    Pref(PrefAction),
}

#[derive(Clone, Copy, Debug)]
struct HitBox {
    rect: RECT,
    action: HitAction,
}

/// Queued hardware write payload handed off from the flyout to `TrayApp`'s one-shot worker thread.
#[derive(Clone, Debug)]
pub struct PendingWrite {
    pub device_key: String,
    /// Exact Windows HID collection path observed for this mouse (1-to-1 routing across shared PIDs).
    pub hid_path: Option<String>,
    /// Protocol slot index (`0xFF` default; `1..=6` for multi-slot Logitech receivers).
    pub device_index: u8,
    pub vid_pid: (u16, u16),
    pub connection: ConnectionMode,
    pub param: WriteParam,
    /// Snapshot of the open card's `DriverInfo` so the worker skips a redundant pre-write HID read.
    pub driver_hint: Option<DriverInfo>,
}

/// Classified write outcome error returned from the one-shot background write worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteErrKind {
    Offline,
    Failed(&'static str),
}

/// Active mouse-down hold state on a DPI stepper pill (`±10` / `±1` / `±50`).
#[derive(Clone, Copy, Debug)]
struct DpiHoldState {
    card_idx: usize,
    delta: i32,
    rect: RECT,
    repeating: bool,
}

/// Short-lived footer feedback shown during/after a hardware write attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FeedbackTone {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WriteFeedback {
    text: String,
    tone: FeedbackTone,
}

/// Dynamically allocated Win32 child `EDIT` control created ONLY while the DPI drawer is open
/// and destroyed immediately when DPI collapses or the flyout closes (zero idle memory impact).
struct DpiEditHost {
    hwnd: HWND,
    card_idx: usize,
    orig_wndproc: WNDPROC,
    _font: OwnedGdiObj,
    bg_brush: OwnedGdiObj,
}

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
    pub device_key: String,
    /// Exact Windows HID collection path for 1-to-1 multi-device write routing.
    pub hid_path: Option<String>,
    /// Protocol slot index (`0xFF` default; `1..=6` for multi-slot Logitech receivers).
    pub device_index: u8,
    pub vid_pid: (u16, u16),
    pub name: String,
    pub percent: Option<u8>,
    pub voltage_mv: Option<u16>,
    pub charging: bool,
    pub online: bool,
    /// True while a one-shot background probe is fetching live `DriverInfo` right after 0ms open.
    pub loading_driver: bool,
    pub connection: ConnectionMode,
    pub protocol: ProtocolKind,
    pub driver: Option<DriverInfo>,
    pub caps: WriteCaps,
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

/// Formats the connection badge label & tone (`2.4G`, `有线充电`/`Charging`, `有线`/`Wired`, `休眠缓存`/`Sleep Cache`).
pub fn format_connection_badge(
    online: bool,
    charging: bool,
    connection: ConnectionMode,
    lang: Lang,
) -> (&'static str, BadgeTone) {
    let tr = i18n::strings(lang);
    if !online {
        return (tr.badge_sleep, BadgeTone::Muted);
    }
    if charging {
        return (tr.badge_charging, BadgeTone::Green);
    }
    match connection {
        ConnectionMode::Wired => (tr.badge_wired, BadgeTone::Blue),
        ConnectionMode::Wireless => (tr.badge_wireless, BadgeTone::Blue),
    }
}

/// Extracts compact `(kind, key, value)` entries from `DriverInfo` for the 2-column grid,
/// gracefully omitting unsupported (`None`) fields.
pub fn build_param_items(info: &DriverInfo, lang: Lang) -> Vec<(ParamKind, &'static str, String)> {
    let tr = i18n::strings(lang);
    let mut items = Vec::with_capacity(9);

    if let Some(dpi) = info.active_dpi {
        let val = i18n::format_dpi_compact(
            dpi,
            info.active_dpi_stage,
            info.dpi_stages.as_ref().map(Vec::len),
            lang,
        );
        items.push((ParamKind::Dpi, tr.param_dpi, val));
    }
    if let Some(hz) = info.polling_rate_hz {
        items.push((ParamKind::Polling, tr.param_polling, format!("{hz} Hz")));
    }
    if let Some(lod) = info.lod_mm {
        items.push((ParamKind::Lod, tr.param_lod, format!("{lod:.1} mm")));
    }
    if let Some(secs) = info.sleep_secs {
        items.push((
            ParamKind::Sleep,
            tr.param_sleep,
            i18n::format_sleep_compact(secs, lang),
        ));
    }
    if let Some(ms) = info.debounce_ms {
        items.push((ParamKind::Debounce, tr.param_debounce, format!("{ms} ms")));
    }
    if let Some(turbo) = info.turbo_20k {
        let label = if turbo {
            tr.turbo_val_on
        } else {
            tr.turbo_val_off
        };
        items.push((ParamKind::Turbo20k, tr.param_turbo_20k, label.to_string()));
    }

    let mut sensor_flags = Vec::new();
    if let Some(ms) = info.motion_sync {
        sensor_flags.push(if ms {
            tr.sensor_ms_on
        } else {
            tr.sensor_ms_off
        });
    }
    if let Some(angle) = info.angle_snapping {
        sensor_flags.push(if angle {
            tr.sensor_angle_on
        } else {
            tr.sensor_angle_off
        });
    }
    if let Some(ripple) = info.ripple_control {
        sensor_flags.push(if ripple {
            tr.sensor_ripple_on
        } else {
            tr.sensor_ripple_off
        });
    }
    if !sensor_flags.is_empty() {
        items.push((ParamKind::Sensor, tr.param_sensor, sensor_flags.join(" · ")));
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
        items.push((ParamKind::Firmware, tr.param_firmware, fw_str));
    }

    items
}

/// Extracts compact `(key, value)` pairs from `DriverInfo` for tests and compatibility.
#[cfg(test)]
pub fn build_param_pairs(info: &DriverInfo, lang: Lang) -> Vec<(&'static str, String)> {
    build_param_items(info, lang)
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .collect()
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
    left: (ParamKind, &'static str, String),
    right: Option<(ParamKind, &'static str, String)>,
    full_width: bool,
}

fn approx_halfwidth_units(s: &str) -> usize {
    s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}

fn layout_param_rows(items: Vec<(ParamKind, &'static str, String)>) -> Vec<GridRow> {
    let mut normal = Vec::new();
    let mut turbo: Option<(ParamKind, &'static str, String)> = None;
    let mut wide = Vec::new();
    for item in items {
        if item.0 == ParamKind::Turbo20k {
            turbo = Some(item);
        } else if item.0 == ParamKind::Sensor || approx_halfwidth_units(&item.2) > 20 {
            wide.push(item);
        } else {
            normal.push(item);
        }
    }
    // Keep the 2-column grid visually balanced with zero awkward half-empty rows:
    // - If `normal` has an odd count (e.g. 5 items when firmware is absent), pair `20K Mode`
    //   into the trailing right column (`[Debounce | 20K Mode]`).
    // - If `normal` has an even count (e.g. classic 6-tile grid: DPI/Polling, LOD/Sleep,
    //   Debounce/Firmware), give `20K Mode` a clean full-width row directly above `Sensor`.
    if let Some(t) = turbo {
        if normal.len() % 2 == 1 {
            normal.push(t);
        } else {
            wide.insert(0, t);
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

/// Returns `true` when `kind` on `card` can expand an inline drawer (either hardware-verified
/// writable or carrying an explicit read-only lock explanation for `20K Mode`).
fn is_param_editable(card: &FlyoutCard, kind: ParamKind) -> bool {
    if !card.online {
        return false;
    }
    let Some(info) = card.driver.as_ref() else {
        return false;
    };
    match kind {
        ParamKind::Turbo20k => {
            (card.caps.writable && card.caps.can_turbo_20k)
                || (info.turbo_20k.is_some() && card.caps.turbo_20k_lock.is_some())
        }
        _ if !card.caps.writable => false,
        ParamKind::Dpi => {
            card.caps.can_edit_dpi && info.active_dpi.is_some() && info.active_dpi_stage.is_some()
        }
        ParamKind::Polling => !card.caps.polling_rates.is_empty(),
        ParamKind::Lod => !card.caps.lod_tenths_mm.is_empty(),
        ParamKind::Sleep => !card.caps.sleep_secs.is_empty(),
        ParamKind::Debounce => !card.caps.debounce_presets_ms.is_empty(),
        ParamKind::Sensor => {
            card.caps.can_motion_sync
                || card.caps.can_angle_snapping
                || card.caps.can_ripple_control
        }
        ParamKind::Firmware => false,
    }
}

/// Number of pill rows inside an expanded drawer for `kind` on `card`.
fn drawer_pill_rows(card: &FlyoutCard, kind: ParamKind) -> i32 {
    match kind {
        ParamKind::Dpi => {
            let stage_count = card
                .driver
                .as_ref()
                .and_then(|d| d.dpi_stages.as_ref())
                .map(Vec::len)
                .unwrap_or(0);
            let stage_rows = if stage_count == 0 {
                0
            } else if stage_count <= 4 {
                1
            } else {
                2
            };
            // Stage row(s) + 1 numeric adjust row (`[-10] [EDIT] [+10]   [✓]`)
            stage_rows + 1
        }
        ParamKind::Lod => {
            // 11-stop sensors (Pulsar 3955 / ATK) lay out cleanly on 2 compact rows (6 + 5).
            if card.caps.lod_tenths_mm.len() > 6 {
                2
            } else {
                1
            }
        }
        ParamKind::Polling
        | ParamKind::Sleep
        | ParamKind::Debounce
        | ParamKind::Turbo20k
        | ParamKind::Sensor => 1,
        ParamKind::Firmware => 0,
    }
}

/// Logical height (at 96 DPI) added beneath a grid row when its accordion drawer is expanded.
fn drawer_logical_height(card: &FlyoutCard, kind: ParamKind) -> i32 {
    let rows = drawer_pill_rows(card, kind);
    if rows <= 0 {
        return 0;
    }
    let hint_extra = if kind == ParamKind::Turbo20k {
        DRAWER_HINT_GAP + DRAWER_HINT_H
    } else {
        0
    };
    DRAWER_TOP_GAP
        + DRAWER_PAD_TOP
        + rows * PILL_H
        + (rows - 1) * PILL_GAP_Y
        + hint_extra
        + DRAWER_PAD_BOT
        + DRAWER_BOT_GAP
}

fn readonly_notice_text(notice: ReadOnlyNotice, lang: Lang) -> &'static str {
    let tr = i18n::strings(lang);
    match notice {
        ReadOnlyNotice::DriverlessHardware => tr.flyout_readonly_driverless,
        ReadOnlyNotice::OnboardProfileMode => tr.flyout_readonly_onboard,
        ReadOnlyNotice::ReadOnlySubmodel => tr.flyout_readonly_submodel,
    }
}

fn card_logical_height(
    card: &FlyoutCard,
    card_idx: usize,
    expanded: Option<ExpandedSection>,
    lang: Lang,
) -> i32 {
    // Top pad (12) + name/pct row (24) + badge/mV row (22) + gap (8) + bar (5) + bottom pad (12) = 83
    if !card.online {
        // gap (10) + divider (1) + gap (10) + sleep message (20)
        return CARD_HEADER_H + 41;
    }
    let items = card
        .driver
        .as_ref()
        .map(|d| build_param_items(d, lang))
        .unwrap_or_default();
    if items.is_empty() {
        return CARD_HEADER_H + 39;
    }
    let rows = layout_param_rows(items);
    let extra = match expanded {
        Some(ex) if ex.card_idx == card_idx && is_param_editable(card, ex.kind) => {
            drawer_logical_height(card, ex.kind)
        }
        _ => 0,
    };
    let readonly_banner_h = if !card.caps.writable && card.caps.readonly_notice.is_some() {
        22
    } else {
        0
    };
    // gap (10) + divider (1) + gap (11) + rows * stride - trailing row gap + expanded drawer + optional notice
    CARD_HEADER_H + 22 + (rows.len() as i32) * PARAM_ROW_STRIDE - PARAM_ROW_GAP
        + extra
        + readonly_banner_h
}

// Logical vertical spacing constants for the built-in Settings view card.
const SETTINGS_HEADER_H: i32 = 26;
const SETTINGS_SEC_LABEL_H: i32 = 16;
const SETTINGS_SEC_LABEL_GAP: i32 = 6;
const SETTINGS_SEC_GAP: i32 = 12;
const SETTINGS_SEC_H: i32 = SETTINGS_SEC_LABEL_H + SETTINGS_SEC_LABEL_GAP + PILL_H;
const SETTINGS_TOGGLE_ROW_H: i32 = 34;
const SETTINGS_TOGGLE_ROW_GAP: i32 = 2;
const SETTINGS_TOGGLE_W: i32 = 36;
const SETTINGS_TOGGLE_H: i32 = 18;

const fn footer_logical_height(view: FlyoutView) -> i32 {
    match view {
        FlyoutView::Devices => FOOTER_H,
        FlyoutView::Settings => SETTINGS_FOOTER_H,
    }
}

/// Constant Settings card height regardless of `display_mode` so toggling `TaskbarWidget` <->
/// `TrayIconOnly` keeps the Widget Size row in place (softly disabled) without jumping the cursor.
const fn settings_card_logical_height() -> i32 {
    // top pad (12) + header (26) + gap (10) + divider (1) + gap (12)
    // + 4 segmented pill sections (4 * 48 + 3 * 12)
    // + divider gap (12) + divider (1) + gap (8)
    // + 2 Win11 toggle switch rows (2 * 34 + 2) + bottom pad (10)
    12 + SETTINGS_HEADER_H
        + 10
        + 1
        + 12
        + 4 * SETTINGS_SEC_H
        + 3 * SETTINGS_SEC_GAP
        + 12
        + 1
        + 8
        + 2 * SETTINGS_TOGGLE_ROW_H
        + SETTINGS_TOGGLE_ROW_GAP
        + 10
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FlyoutMetrics {
    width: i32,
    height: i32,
    viewport_height: i32,
    max_scroll: i32,
}

fn compute_flyout_metrics_for_view(
    view: FlyoutView,
    cards: &[FlyoutCard],
    expanded: Option<ExpandedSection>,
    _prefs: FlyoutPrefs,
    work: RECT,
    dpi: u32,
    lang: Lang,
) -> FlyoutMetrics {
    let s = |v: i32| scale_px(v, dpi);
    let footer_h = s(footer_logical_height(view));
    let content_logical_h = match view {
        FlyoutView::Settings => 12 + settings_card_logical_height() + 10,
        FlyoutView::Devices => {
            if cards.is_empty() {
                // top 12 + empty card 68 + bottom gap 10
                12 + 68 + 10
            } else {
                let cards_sum: i32 = cards
                    .iter()
                    .enumerate()
                    .map(|(idx, c)| card_logical_height(c, idx, expanded, lang))
                    .sum();
                let gaps = (cards.len().saturating_sub(1) as i32) * 8;
                12 + cards_sum + gaps + 10
            }
        }
    };
    let content_h = s(content_logical_h.max(80));
    let work_h = (work.bottom - work.top).max(s(220));
    let max_win_h = (work_h - s(24)).clamp(s(160), s(760));
    let min_win_h = s(120).min(max_win_h);
    let height = (content_h + footer_h).clamp(min_win_h, max_win_h);
    let viewport_height = (height - footer_h).max(1);
    let max_scroll = (content_h - viewport_height).max(0);
    FlyoutMetrics {
        width: s(FLYOUT_LOGICAL_WIDTH),
        height,
        viewport_height,
        max_scroll,
    }
}

#[cfg(test)]
fn compute_flyout_metrics(
    cards: &[FlyoutCard],
    expanded: Option<ExpandedSection>,
    work: RECT,
    dpi: u32,
    lang: Lang,
) -> FlyoutMetrics {
    let default_prefs = FlyoutPrefs {
        display_mode: DisplayMode::TaskbarWidget,
        widget_size: WidgetSize::Standard,
        poll_interval_mins: 10,
        language: lang,
        show_sleeping: true,
        autostart: false,
    };
    compute_flyout_metrics_for_view(
        FlyoutView::Devices,
        cards,
        expanded,
        default_prefs,
        work,
        dpi,
        lang,
    )
}

/// Computes the vertical span `(row_top, drawer_bottom)` of `expanded` in un-scrolled content
/// coordinates so opening an accordion near the bottom can smoothly scroll it into view.
fn locate_expanded_drawer_span(
    cards: &[FlyoutCard],
    expanded: Option<ExpandedSection>,
    dpi: u32,
    lang: Lang,
) -> Option<(i32, i32)> {
    let ex = expanded?;
    let card = cards.get(ex.card_idx)?;
    if !is_param_editable(card, ex.kind) {
        return None;
    }
    let s = |v: i32| scale_px(v, dpi);
    let mut y = s(12);
    for (idx, c) in cards.iter().enumerate() {
        let ch = s(card_logical_height(c, idx, expanded, lang));
        if idx == ex.card_idx {
            let bar_h = s(5).max(4);
            let mut cy = y + s(12) + s(24) + s(22) + s(8) + bar_h + s(10) + s(11);
            let items = c.driver.as_ref().map(|d| build_param_items(d, lang))?;
            let rows = layout_param_rows(items);
            let row_stride = s(PARAM_ROW_STRIDE);
            for row in rows {
                let row_top = cy;
                let has_kind =
                    row.left.0 == ex.kind || row.right.as_ref().is_some_and(|r| r.0 == ex.kind);
                cy += row_stride;
                if has_kind {
                    let dh = s(drawer_logical_height(c, ex.kind));
                    return Some((row_top, cy + dh));
                }
            }
            return None;
        }
        y += ch + s(8);
    }
    None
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
    text_disabled: COLORREF,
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
    cell_hover_bg: COLORREF,
    cell_active_bg: COLORREF,
    drawer_bg: COLORREF,
    pill_bg: COLORREF,
    pill_hover_bg: COLORREF,
    pill_disabled_bg: COLORREF,
    pill_disabled_active_bg: COLORREF,
    pill_active_fg: COLORREF,
    edit_bg: COLORREF,
    edit_border: COLORREF,
    edit_bottom_rest: COLORREF,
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
            text_disabled: rgb(0xA4, 0xA4, 0xA4),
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
            cell_hover_bg: rgb(0xF4, 0xF6, 0xFA),
            cell_active_bg: rgb(0xEB, 0xF4, 0xFC),
            drawer_bg: rgb(0xF6, 0xF7, 0xF9),
            pill_bg: rgb(0xEC, 0xEF, 0xF4),
            pill_hover_bg: rgb(0xE0, 0xE5, 0xEE),
            pill_disabled_bg: rgb(0xF6, 0xF7, 0xF9),
            pill_disabled_active_bg: rgb(0xEB, 0xEE, 0xF3),
            pill_active_fg: rgb(0xFF, 0xFF, 0xFF),
            edit_bg: rgb(0xFF, 0xFF, 0xFF),
            edit_border: rgb(0xDC, 0xE1, 0xE8),
            edit_bottom_rest: rgb(0x8C, 0x94, 0xA0),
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
            text_disabled: rgb(0x6C, 0x6C, 0x6C),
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
            cell_hover_bg: rgb(0x35, 0x35, 0x35),
            cell_active_bg: rgb(0x1E, 0x33, 0x45),
            drawer_bg: rgb(0x23, 0x23, 0x23),
            pill_bg: rgb(0x32, 0x32, 0x32),
            pill_hover_bg: rgb(0x3E, 0x3E, 0x3E),
            pill_disabled_bg: rgb(0x2E, 0x2E, 0x2E),
            pill_disabled_active_bg: rgb(0x38, 0x38, 0x38),
            pill_active_fg: rgb(0x14, 0x14, 0x14),
            edit_bg: rgb(0x1E, 0x1E, 0x1E),
            edit_border: rgb(0x42, 0x42, 0x42),
            edit_bottom_rest: rgb(0x78, 0x78, 0x78),
        }
    }
}

struct FlyoutState {
    owner_hwnd: HWND,
    anchor: RECT,
    dpi: u32,
    light: bool,
    lang: Lang,
    view: FlyoutView,
    prefs: FlyoutPrefs,
    pending_prefs: Vec<PrefAction>,
    cards: Vec<FlyoutCard>,
    updated_hhmm: String,
    refresh_btn_rect: RECT,
    refresh_hovered: bool,
    lang_btn_rect: RECT,
    lang_hovered: bool,
    settings_btn_rect: RECT,
    settings_hovered: bool,
    expanded: Option<ExpandedSection>,
    hit_boxes: Vec<HitBox>,
    hovered_action: Option<HitAction>,
    dpi_edit: Option<DpiEditHost>,
    dpi_edit_rect: Option<RECT>,
    dpi_edit_focused: bool,
    dpi_hold: Option<DpiHoldState>,
    dpi_pending_commit: Option<(usize, u32)>,
    collapse_after_write: bool,
    writing: bool,
    pending_write: Option<PendingWrite>,
    feedback: Option<WriteFeedback>,
    suppress_deactivate: bool,
    deactivate_guard_until_ms: u64,
    mouse_tracked: bool,
    scroll_y: i32,
    max_scroll: i32,
    viewport_h: i32,
}

/// Returns `true` for CJK ideographs and full-width CJK punctuation so they render in
/// `Microsoft YaHei UI`, while all ASCII (digits, Latin letters, spaces, punctuation) and
/// common symbols (`·`, `—`, `…`) stay strictly in `Segoe UI Variable Text`.
fn is_cjk_char(c: char) -> bool {
    ('\u{2E80}'..='\u{9FFF}').contains(&c)
        || ('\u{F900}'..='\u{FAFF}').contains(&c)
        || ('\u{FF00}'..='\u{FFEF}').contains(&c)
}

/// Splits `text` into contiguous `(is_cjk, slice)` runs without allocating new strings.
fn split_script_runs(text: &str) -> Vec<(bool, &str)> {
    let mut runs = Vec::new();
    let mut iter = text.char_indices();
    let Some((mut start, first)) = iter.next() else {
        return runs;
    };
    let mut cur_cjk = is_cjk_char(first);
    for (idx, ch) in iter {
        let next_cjk = is_cjk_char(ch);
        if next_cjk != cur_cjk {
            runs.push((cur_cjk, &text[start..idx]));
            start = idx;
            cur_cjk = next_cjk;
        }
    }
    runs.push((cur_cjk, &text[start..]));
    runs
}

#[derive(Clone, Copy)]
enum TextAlign {
    Left,
    Center,
    Right,
}

struct FontPair {
    cjk: OwnedGdiObj,
    latin: OwnedGdiObj,
    cjk_tm: TEXTMETRICW,
    latin_tm: TEXTMETRICW,
}

impl FontPair {
    fn new(hdc: HDC, cjk_px: i32, latin_px: i32, weight: i32) -> Self {
        let cjk = make_cleartype_font(w!("Microsoft YaHei UI"), cjk_px, weight);
        let latin = make_cleartype_font(w!("Segoe UI Variable Text"), latin_px, weight);
        let (cjk_tm, latin_tm) = unsafe {
            let old = SelectObject(hdc, cjk.0);
            let mut ctm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(hdc, &mut ctm);
            SelectObject(hdc, latin.0);
            let mut ltm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(hdc, &mut ltm);
            SelectObject(hdc, old);
            (ctm, ltm)
        };
        Self {
            cjk,
            latin,
            cjk_tm,
            latin_tm,
        }
    }

    fn font(&self, is_cjk: bool) -> HGDIOBJ {
        if is_cjk { self.cjk.0 } else { self.latin.0 }
    }

    fn tm(&self, is_cjk: bool) -> &TEXTMETRICW {
        if is_cjk { &self.cjk_tm } else { &self.latin_tm }
    }

    /// Shared typographic baseline inside `rc`, anchored to the Latin font's vertical center so
    /// pure-Latin and mixed CJK+Latin text across adjacent columns share the exact same baseline.
    fn baseline_y(&self, rc: RECT) -> i32 {
        let rc_h = rc.bottom - rc.top;
        rc.top + (rc_h - self.latin_tm.tmHeight) / 2 + self.latin_tm.tmAscent
    }
}

fn make_cleartype_font(face: PCWSTR, height_px: i32, weight: i32) -> OwnedGdiObj {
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
            face,
        )
    };
    OwnedGdiObj(HGDIOBJ(font.0))
}

fn measure_text_width(hdc: HDC, text: &str) -> i32 {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return 0;
    }
    let mut sz = SIZE::default();
    unsafe {
        if GetTextExtentPoint32W(hdc, &wide, &mut sz).as_bool() {
            sz.cx
        } else {
            0
        }
    }
}

/// Measures the exact pixel width of `text` summed across its segmented CJK / Latin runs.
fn measure_runs_width(hdc: HDC, fonts: &FontPair, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let runs = split_script_runs(text);
    let mut total = 0i32;
    unsafe {
        let old = SelectObject(hdc, fonts.latin.0);
        for (is_cjk, seg) in runs {
            SelectObject(hdc, fonts.font(is_cjk));
            total += measure_text_width(hdc, seg);
        }
        SelectObject(hdc, old);
    }
    total
}

/// Draws `text` using segmented CJK (`Microsoft YaHei UI`) / Latin (`Segoe UI Variable Text`) runs
/// aligned to a single shared typographic baseline (`baseline_y - tm.tmAscent`), with optional
/// ellipsis truncation when the text exceeds `rc`'s width.
fn draw_runs(
    hdc: HDC,
    fonts: &FontPair,
    text: &str,
    rc: RECT,
    color: COLORREF,
    align: TextAlign,
    ellipsis: bool,
) {
    if text.is_empty() || rc.right <= rc.left || rc.bottom <= rc.top {
        return;
    }
    let avail_w = rc.right - rc.left;
    let total_w = measure_runs_width(hdc, fonts, text);

    let (prefix, append_ellipsis, drawn_w) = if ellipsis && total_w > avail_w {
        let ell_w = unsafe {
            let old = SelectObject(hdc, fonts.latin.0);
            let w = measure_text_width(hdc, "…");
            SelectObject(hdc, old);
            w
        };
        let budget = (avail_w - ell_w).max(0);
        let mut acc_w = 0i32;
        let mut cut = 0usize;
        let mut char_buf = [0u8; 4];
        unsafe {
            let old = SelectObject(hdc, fonts.latin.0);
            for (idx, ch) in text.char_indices() {
                let is_cjk = is_cjk_char(ch);
                SelectObject(hdc, fonts.font(is_cjk));
                let cw = measure_text_width(hdc, ch.encode_utf8(&mut char_buf));
                if acc_w + cw > budget {
                    break;
                }
                acc_w += cw;
                cut = idx + ch.len_utf8();
            }
            SelectObject(hdc, old);
        }
        (&text[..cut], true, acc_w + ell_w)
    } else {
        (text, false, total_w)
    };

    let mut x = match align {
        TextAlign::Left => rc.left,
        TextAlign::Center => rc.left + (avail_w - drawn_w) / 2,
        TextAlign::Right => rc.right - drawn_w,
    };
    let baseline_y = fonts.baseline_y(rc);

    unsafe {
        SetTextColor(hdc, color);
        let old = SelectObject(hdc, fonts.latin.0);
        for (is_cjk, seg) in split_script_runs(prefix) {
            SelectObject(hdc, fonts.font(is_cjk));
            let y = baseline_y - fonts.tm(is_cjk).tmAscent;
            let wide: Vec<u16> = seg.encode_utf16().collect();
            let _ = ExtTextOutW(
                hdc,
                x,
                y,
                ETO_CLIPPED,
                Some(&rc),
                PCWSTR(wide.as_ptr()),
                wide.len() as u32,
                None,
            );
            let mut sz = SIZE::default();
            if GetTextExtentPoint32W(hdc, &wide, &mut sz).as_bool() {
                x += sz.cx;
            }
        }
        if append_ellipsis {
            SelectObject(hdc, fonts.latin.0);
            let y = baseline_y - fonts.latin_tm.tmAscent;
            let wide: Vec<u16> = "…".encode_utf16().collect();
            let _ = ExtTextOutW(
                hdc,
                x,
                y,
                ETO_CLIPPED,
                Some(&rc),
                PCWSTR(wide.as_ptr()),
                wide.len() as u32,
                None,
            );
        }
        SelectObject(hdc, old);
    }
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

fn draw_checkmark(hdc: HDC, rc: RECT, color: COLORREF, dpi: u32) {
    let cx = (rc.left + rc.right) / 2;
    let cy = (rc.top + rc.bottom) / 2;
    let pen_w = (scale_px(17, dpi) / 10).max(2);
    let dx1 = scale_px(4, dpi).max(3);
    let dy1 = scale_px(0, dpi);
    let dx2 = scale_px(1, dpi).max(1);
    let dy2 = scale_px(3, dpi).max(2);
    let dx3 = scale_px(5, dpi).max(4);
    let dy3 = scale_px(3, dpi).max(3);
    unsafe {
        let pen = OwnedGdiObj(HGDIOBJ(CreatePen(PS_SOLID, pen_w, color).0));
        let old = SelectObject(hdc, pen.0);
        let _ = MoveToEx(hdc, cx - dx1, cy + dy1, None);
        let _ = LineTo(hdc, cx - dx2, cy + dy2);
        let _ = LineTo(hdc, cx + dx3, cy - dy3);
        SelectObject(hdc, old);
    }
}

/// Composites a top-down premultiplied BGRA pixel buffer onto `dst_hdc` using `GdiAlphaBlend`
/// (`AC_SRC_ALPHA`), freeing the temporary DC and DIB section immediately before returning.
fn blit_premul_bgra(dst_hdc: HDC, dst_x: i32, dst_y: i32, w: i32, h: i32, bgra: &[u32]) {
    if w <= 0 || h <= 0 || bgra.len() < (w * h) as usize {
        return;
    }
    unsafe {
        let src_dc = OwnedDc(CreateCompatibleDC(Some(dst_hdc)));
        if src_dc.0.0.is_null() {
            return;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(src_dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            return;
        };
        let _bmp_guard = OwnedGdiObj(HGDIOBJ(bmp.0));
        if bits.is_null() {
            return;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        dst.copy_from_slice(&bgra[..(w * h) as usize]);
        let _ = GdiFlush();

        let old = SelectObject(src_dc.0, HGDIOBJ(bmp.0));
        let bf = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = GdiAlphaBlend(dst_hdc, dst_x, dst_y, w, h, src_dc.0, 0, 0, w, h, bf);
        SelectObject(src_dc.0, old);
    }
}

/// Draws the Win11 `Segoe Fluent Icons` `\u{E713}` (fallback `Segoe MDL2 Assets`) Settings gear
/// centered inside `rc` using 4x supersampling + 4x4 downsampling + premultiplied `GdiAlphaBlend`.
fn draw_gear_icon(hdc: HDC, rc: RECT, fg: COLORREF, dpi: u32) {
    let (gw, gh, alpha) = rasterize_fluent_gear_icon(13.0, 14, dpi);
    if gw == 0 || gh == 0 {
        return;
    }
    let r = fg.0 & 0xFF;
    let g = (fg.0 >> 8) & 0xFF;
    let b = (fg.0 >> 16) & 0xFF;
    let bgra: Vec<u32> = alpha
        .iter()
        .map(|&a| {
            let af = u32::from(a);
            let pr = (r * af + 127) / 255;
            let pg = (g * af + 127) / 255;
            let pb = (b * af + 127) / 255;
            (af << 24) | (pr << 16) | (pg << 8) | pb
        })
        .collect();
    let dx = rc.left + ((rc.right - rc.left) - gw as i32) / 2;
    let dy = rc.top + ((rc.bottom - rc.top) - gh as i32) / 2;
    blit_premul_bgra(hdc, dx, dy, gw as i32, gh as i32, &bgra);
}

/// Draws a 4x supersampled Win11 native Fluent Toggle Switch composited via `GdiAlphaBlend`.
fn draw_toggle_switch(hdc: HDC, rc: RECT, checked: bool, hovered: bool, light: bool) {
    let w = (rc.right - rc.left).max(0) as usize;
    let h = (rc.bottom - rc.top).max(0) as usize;
    if w == 0 || h == 0 {
        return;
    }
    let bgra = render_toggle_switch_bgra(w, h, checked, hovered, light);
    blit_premul_bgra(hdc, rc.left, rc.top, w as i32, h as i32, &bgra);
}

/// Draws a soft-disabled borderless rounded pill (used for Widget Size in Tray-icon-only mode).
fn draw_pill_disabled(
    hdc: HDC,
    fonts: &FontPair,
    rc: RECT,
    text: &str,
    remembered_active: bool,
    th: &FlyoutTheme,
    dpi: u32,
) {
    let radius = scale_px(6, dpi).max(4);
    let fill = if remembered_active {
        th.pill_disabled_active_bg
    } else {
        th.pill_disabled_bg
    };
    draw_round_box(hdc, rc, radius, fill, fill);
    draw_runs(
        hdc,
        fonts,
        text,
        rc,
        th.text_disabled,
        TextAlign::Center,
        false,
    );
}

/// Draws a borderless Win11 Fluent rounded pill button (subtle tinted fill when idle/hovered,
/// solid Fluent accent blue when active).
#[allow(clippy::too_many_arguments)]
fn draw_pill(
    hdc: HDC,
    fonts: &FontPair,
    rc: RECT,
    text: &str,
    active: bool,
    hovered: bool,
    th: &FlyoutTheme,
    dpi: u32,
) {
    let radius = scale_px(6, dpi).max(4);
    let (fill, fg) = if active {
        (th.accent_blue, th.pill_active_fg)
    } else if hovered {
        (th.pill_hover_bg, th.text_primary)
    } else {
        (th.pill_bg, th.text_primary)
    };
    draw_round_box(hdc, rc, radius, fill, fill);
    draw_runs(hdc, fonts, text, rc, fg, TextAlign::Center, false);
}

/// Draws the Win11 Fluent TextBox frame behind the dynamically hosted native `EDIT` control,
/// with a resting bottom hairline and a 2px accent-blue bottom focus bar when active.
fn draw_fluent_edit_box(hdc: HDC, rc: RECT, focused: bool, th: &FlyoutTheme, dpi: u32) {
    let s = |v: i32| scale_px(v, dpi);
    let radius = s(6).max(4);
    draw_round_box(hdc, rc, radius, th.edit_bg, th.edit_border);

    let bar_h = if focused { s(2).max(2) } else { 1 };
    let bar_color = if focused {
        th.accent_blue
    } else {
        th.edit_bottom_rest
    };
    let inset = s(4).max(3);
    if rc.right - rc.left > inset * 2 {
        let bar_rc = RECT {
            left: rc.left + inset,
            top: rc.bottom - bar_h,
            right: rc.right - inset,
            bottom: rc.bottom,
        };
        unsafe {
            let brush = OwnedGdiObj(HGDIOBJ(CreateSolidBrush(bar_color).0));
            let _ = FillRect(
                hdc,
                &bar_rc,
                windows::Win32::Graphics::Gdi::HBRUSH(brush.0.0),
            );
        }
    }
}

/// Geometry of the DPI numeric adjust row:
/// - 6 controls when the sensor natively supports 1-DPI fine stepping:
///   `[-10] [-1] [EDIT] [+1] [+10]  [✓]`
/// - 4 controls for 10-step / 50-step sensors:
///   `[-10/-50] [EDIT] [+10/+50]  [✓]`
#[derive(Clone, Copy, Debug)]
struct DpiAdjustRowRects {
    coarse_minus: RECT,
    fine_minus: Option<RECT>,
    edit: RECT,
    fine_plus: Option<RECT>,
    coarse_plus: RECT,
    apply: RECT,
}

/// Computes the symmetric Fluent rects for the DPI numeric adjust row.
fn dpi_adjust_row_rects(
    x0: i32,
    x1: i32,
    top: i32,
    pill_h: i32,
    has_fine: bool,
    dpi: u32,
) -> DpiAdjustRowRects {
    let s = |v: i32| scale_px(v, dpi);
    if has_fine {
        let gap = s(4);
        let group_gap = s(8);
        let coarse_w = s(38);
        let fine_w = s(30);
        let apply_w = s(36);

        let apply = RECT {
            left: x1 - apply_w,
            top,
            right: x1,
            bottom: top + pill_h,
        };
        let coarse_plus = RECT {
            left: apply.left - group_gap - coarse_w,
            top,
            right: apply.left - group_gap,
            bottom: top + pill_h,
        };
        let fine_plus_rc = RECT {
            left: coarse_plus.left - gap - fine_w,
            top,
            right: coarse_plus.left - gap,
            bottom: top + pill_h,
        };
        let coarse_minus = RECT {
            left: x0,
            top,
            right: x0 + coarse_w,
            bottom: top + pill_h,
        };
        let fine_minus_rc = RECT {
            left: coarse_minus.right + gap,
            top,
            right: coarse_minus.right + gap + fine_w,
            bottom: top + pill_h,
        };
        let edit = RECT {
            left: fine_minus_rc.right + gap,
            top,
            right: (fine_plus_rc.left - gap).max(fine_minus_rc.right + gap + s(32)),
            bottom: top + pill_h,
        };
        DpiAdjustRowRects {
            coarse_minus,
            fine_minus: Some(fine_minus_rc),
            edit,
            fine_plus: Some(fine_plus_rc),
            coarse_plus,
            apply,
        }
    } else {
        let gap = s(PILL_GAP_X);
        let group_gap = s(10);
        let step_w = s(46);
        let apply_w = s(44);

        let apply = RECT {
            left: x1 - apply_w,
            top,
            right: x1,
            bottom: top + pill_h,
        };
        let plus_right = apply.left - group_gap;
        let coarse_plus = RECT {
            left: plus_right - step_w,
            top,
            right: plus_right,
            bottom: top + pill_h,
        };
        let coarse_minus = RECT {
            left: x0,
            top,
            right: x0 + step_w,
            bottom: top + pill_h,
        };
        let edit = RECT {
            left: coarse_minus.right + gap,
            top,
            right: (coarse_plus.left - gap).max(coarse_minus.right + gap + s(32)),
            bottom: top + pill_h,
        };
        DpiAdjustRowRects {
            coarse_minus,
            fine_minus: None,
            edit,
            fine_plus: None,
            coarse_plus,
            apply,
        }
    }
}

/// Computes a row of `count` equal-width pill rectangles spanning `[x0, x1]`.
fn split_row_rects(x0: i32, x1: i32, top: i32, pill_h: i32, count: usize, gap: i32) -> Vec<RECT> {
    if count == 0 {
        return Vec::new();
    }
    let total_w = (x1 - x0).max(1);
    let n = count as i32;
    let total_gaps = gap * (n - 1);
    let usable = (total_w - total_gaps).max(n);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let i_i32 = i as i32;
        let left = x0 + (usable * i_i32) / n + gap * i_i32;
        let right = if i + 1 == count {
            x1
        } else {
            x0 + (usable * (i_i32 + 1)) / n + gap * i_i32
        };
        out.push(RECT {
            left,
            top,
            right,
            bottom: top + pill_h,
        });
    }
    out
}

/// Computes the DPI `EDIT` outer rect (if a DPI drawer is currently expanded) using the exact same
/// vertical coordinates as `paint_flyout`, so `EDIT` creation/repositioning never lags a paint pass.
fn locate_dpi_edit_rect(
    cards: &[FlyoutCard],
    expanded: Option<ExpandedSection>,
    win_w: i32,
    scroll_y: i32,
    dpi: u32,
    lang: Lang,
) -> Option<RECT> {
    let ExpandedSection {
        card_idx,
        kind: ParamKind::Dpi,
    } = expanded?
    else {
        return None;
    };
    let card = cards.get(card_idx)?;
    if !is_param_editable(card, ParamKind::Dpi) {
        return None;
    }
    let s = |v: i32| scale_px(v, dpi);
    let pad_x = s(12);
    let mut y = s(12) - scroll_y;
    for (idx, c) in cards.iter().enumerate() {
        let ch = s(card_logical_height(c, idx, expanded, lang));
        if idx == card_idx {
            let ix0 = pad_x + s(14);
            let ix1 = win_w - pad_x - s(14);
            let bar_h = s(5).max(4);
            let mut cy = y + s(12) + s(24) + s(22) + s(8) + bar_h + s(10) + s(11);
            let items = c.driver.as_ref().map(|d| build_param_items(d, lang))?;
            let rows = layout_param_rows(items);
            let row_stride = s(PARAM_ROW_STRIDE);
            for row in rows {
                let row_has_dpi = row.left.0 == ParamKind::Dpi
                    || row.right.as_ref().is_some_and(|r| r.0 == ParamKind::Dpi);
                cy += row_stride;
                if row_has_dpi {
                    let stage_count = c
                        .driver
                        .as_ref()
                        .and_then(|d| d.dpi_stages.as_ref())
                        .map(Vec::len)
                        .unwrap_or(0);
                    let stage_rows = if stage_count == 0 {
                        0
                    } else if stage_count <= 4 {
                        1
                    } else {
                        2
                    };
                    let dx0 = ix0 + s(DRAWER_INSET_X);
                    let dx1 = ix1 - s(DRAWER_INSET_X);
                    let pill_h = s(PILL_H);
                    let adjust_top = cy
                        + s(DRAWER_TOP_GAP)
                        + s(DRAWER_PAD_TOP)
                        + stage_rows * (pill_h + s(PILL_GAP_Y));
                    let row_rects = dpi_adjust_row_rects(
                        dx0,
                        dx1,
                        adjust_top,
                        pill_h,
                        c.caps.dpi_fine_step.is_some(),
                        dpi,
                    );
                    return Some(row_rects.edit);
                }
            }
            return None;
        }
        y += ch + s(8);
    }
    None
}

/// Pure, deterministic builder for ALL clickable hit boxes (`ToggleSection`, `Write`, `DpiStep`,
/// `DpiSubmit`) and the DPI `EDIT` outer rect across any number of cards and any `scroll_y`.
///
/// Called synchronously from `open_flyout`, `relayout_flyout`, `handle_mouse_wheel`, and
/// `paint_flyout` so mouse clicks never hit stale coordinates before `WM_PAINT` arrives.
fn build_flyout_hit_boxes(
    cards: &[FlyoutCard],
    expanded: Option<ExpandedSection>,
    win_w: i32,
    footer_top: i32,
    scroll_y: i32,
    dpi: u32,
    lang: Lang,
) -> (Vec<HitBox>, Option<RECT>) {
    let mut hit_boxes = Vec::new();
    let mut latest_edit_rect: Option<RECT> = None;
    let s = |v: i32| scale_px(v, dpi);
    let pad_x = s(12);
    let mut y = s(12) - scroll_y;

    for (card_idx, card) in cards.iter().enumerate() {
        let ch = s(card_logical_height(card, card_idx, expanded, lang));
        if y + ch <= 0 || y >= footer_top {
            y += ch + s(8);
            continue;
        }
        if !card.online {
            y += ch + s(8);
            continue;
        }
        let items = card
            .driver
            .as_ref()
            .map(|d| build_param_items(d, lang))
            .unwrap_or_default();
        if items.is_empty() {
            y += ch + s(8);
            continue;
        }

        let ix0 = pad_x + s(14);
        let ix1 = win_w - pad_x - s(14);
        let bar_h = s(5).max(4);
        let mut cy = y + s(12) + s(24) + s(22) + s(8) + bar_h + s(10) + s(11);
        let rows = layout_param_rows(items);
        let col_gap = s(10);
        let col_w = ((ix1 - ix0) - col_gap) / 2;
        let val_bot_off = s(PARAM_KEY_H + PARAM_KEY_VAL_GAP + PARAM_VAL_H);
        let row_stride = s(PARAM_ROW_STRIDE);

        for row in rows {
            let left_x1 = if row.full_width { ix1 } else { ix0 + col_w };
            if is_param_editable(card, row.left.0) {
                hit_boxes.push(HitBox {
                    rect: RECT {
                        left: ix0 - s(4),
                        top: cy - s(1),
                        right: left_x1 + s(4),
                        bottom: cy + val_bot_off + s(2),
                    },
                    action: HitAction::ToggleSection(card_idx, row.left.0),
                });
            }

            let mut expanded_in_row = if expanded
                == Some(ExpandedSection {
                    card_idx,
                    kind: row.left.0,
                })
                && is_param_editable(card, row.left.0)
            {
                Some(row.left.0)
            } else {
                None
            };

            if let Some((rkind, _, _)) = row.right {
                let rx0 = ix0 + col_w + col_gap;
                if is_param_editable(card, rkind) {
                    hit_boxes.push(HitBox {
                        rect: RECT {
                            left: rx0 - s(4),
                            top: cy - s(1),
                            right: ix1 + s(4),
                            bottom: cy + val_bot_off + s(2),
                        },
                        action: HitAction::ToggleSection(card_idx, rkind),
                    });
                }
                if expanded
                    == Some(ExpandedSection {
                        card_idx,
                        kind: rkind,
                    })
                    && is_param_editable(card, rkind)
                {
                    expanded_in_row = Some(rkind);
                }
            }

            cy += row_stride;

            if let Some(ex_kind) = expanded_in_row
                && let Some(info) = card.driver.as_ref()
            {
                let drawer_h = s(drawer_logical_height(card, ex_kind));
                if drawer_h > 0 {
                    let dx0 = ix0 + s(DRAWER_INSET_X);
                    let dx1 = ix1 - s(DRAWER_INSET_X);
                    let pill_h = s(PILL_H);
                    let gap_x = s(PILL_GAP_X);
                    let gap_y = s(PILL_GAP_Y);
                    let mut py = cy + s(DRAWER_TOP_GAP) + s(DRAWER_PAD_TOP);

                    match ex_kind {
                        ParamKind::Polling => {
                            let rects = split_row_rects(
                                dx0,
                                dx1,
                                py,
                                pill_h,
                                card.caps.polling_rates.len(),
                                gap_x,
                            );
                            for (&hz, rc) in card.caps.polling_rates.iter().zip(rects) {
                                hit_boxes.push(HitBox {
                                    rect: rc,
                                    action: HitAction::Write(
                                        card_idx,
                                        WriteParam::PollingRateHz(hz),
                                    ),
                                });
                            }
                        }
                        ParamKind::Lod => {
                            let stops = &card.caps.lod_tenths_mm;
                            if stops.len() > 6 {
                                for (row_idx, slice) in
                                    [&stops[..6], &stops[6..]].iter().enumerate()
                                {
                                    let row_y = py + (row_idx as i32) * (pill_h + gap_y);
                                    let rects = split_row_rects(dx0, dx1, row_y, pill_h, 6, gap_x);
                                    for (&t, &rc) in slice.iter().zip(rects.iter()) {
                                        hit_boxes.push(HitBox {
                                            rect: rc,
                                            action: HitAction::Write(
                                                card_idx,
                                                WriteParam::LodTenthsMm(t),
                                            ),
                                        });
                                    }
                                }
                            } else {
                                let rects =
                                    split_row_rects(dx0, dx1, py, pill_h, stops.len(), gap_x);
                                for (&t, rc) in stops.iter().zip(rects) {
                                    hit_boxes.push(HitBox {
                                        rect: rc,
                                        action: HitAction::Write(
                                            card_idx,
                                            WriteParam::LodTenthsMm(t),
                                        ),
                                    });
                                }
                            }
                        }
                        ParamKind::Sleep => {
                            let mut opts = card.caps.sleep_secs.clone();
                            if let Some(c) = info.sleep_secs
                                && !opts.contains(&c)
                                && c >= 10
                                && c.is_multiple_of(10)
                            {
                                opts.push(c);
                                opts.sort_unstable();
                            }
                            let rects = split_row_rects(dx0, dx1, py, pill_h, opts.len(), gap_x);
                            for (secs, rc) in opts.into_iter().zip(rects) {
                                hit_boxes.push(HitBox {
                                    rect: rc,
                                    action: HitAction::Write(card_idx, WriteParam::SleepSecs(secs)),
                                });
                            }
                        }
                        ParamKind::Debounce => {
                            let mut opts = card.caps.debounce_presets_ms.clone();
                            if let Some(c) = info.debounce_ms
                                && !opts.contains(&c)
                                && c <= card.caps.debounce_max_ms
                            {
                                opts.push(c);
                                opts.sort_unstable();
                            }
                            let rects = split_row_rects(dx0, dx1, py, pill_h, opts.len(), gap_x);
                            for (ms, rc) in opts.into_iter().zip(rects) {
                                hit_boxes.push(HitBox {
                                    rect: rc,
                                    action: HitAction::Write(card_idx, WriteParam::DebounceMs(ms)),
                                });
                            }
                        }
                        ParamKind::Turbo20k => {
                            if card.caps.writable && card.caps.can_turbo_20k {
                                let rects = split_row_rects(dx0, dx1, py, pill_h, 2, gap_x);
                                for (val, rc) in [false, true].into_iter().zip(rects) {
                                    hit_boxes.push(HitBox {
                                        rect: rc,
                                        action: HitAction::Write(
                                            card_idx,
                                            WriteParam::Turbo20k(val),
                                        ),
                                    });
                                }
                            }
                        }
                        ParamKind::Sensor => {
                            let mut params: Vec<WriteParam> = Vec::with_capacity(3);
                            if card.caps.can_motion_sync {
                                params.push(WriteParam::MotionSync(
                                    !info.motion_sync.unwrap_or(false),
                                ));
                            }
                            if card.caps.can_angle_snapping {
                                params.push(WriteParam::AngleSnapping(
                                    !info.angle_snapping.unwrap_or(false),
                                ));
                            }
                            if card.caps.can_ripple_control {
                                params.push(WriteParam::RippleControl(
                                    !info.ripple_control.unwrap_or(false),
                                ));
                            }
                            let rects = split_row_rects(dx0, dx1, py, pill_h, params.len(), gap_x);
                            for (param, rc) in params.into_iter().zip(rects) {
                                hit_boxes.push(HitBox {
                                    rect: rc,
                                    action: HitAction::Write(card_idx, param),
                                });
                            }
                        }
                        ParamKind::Dpi => {
                            if let Some(stages) = info.dpi_stages.as_ref()
                                && !stages.is_empty()
                            {
                                let per_row = if stages.len() <= 4 {
                                    stages.len()
                                } else {
                                    stages.len().div_ceil(2)
                                };
                                for (row_idx, chunk) in stages.chunks(per_row).enumerate() {
                                    let rects =
                                        split_row_rects(dx0, dx1, py, pill_h, per_row, gap_x);
                                    for (col_idx, (_, &rc)) in
                                        chunk.iter().zip(rects.iter()).enumerate()
                                    {
                                        let stage_1based = (row_idx * per_row + col_idx + 1) as u8;
                                        hit_boxes.push(HitBox {
                                            rect: rc,
                                            action: HitAction::Write(
                                                card_idx,
                                                WriteParam::ActiveDpiStage(stage_1based),
                                            ),
                                        });
                                    }
                                    py += pill_h + gap_y;
                                }
                            }

                            let coarse_step = card.caps.dpi_button_step.max(10) as i32;
                            let fine_step = card.caps.dpi_fine_step.map(|v| v as i32);
                            let row_rects = dpi_adjust_row_rects(
                                dx0,
                                dx1,
                                py,
                                pill_h,
                                fine_step.is_some(),
                                dpi,
                            );
                            hit_boxes.push(HitBox {
                                rect: row_rects.coarse_minus,
                                action: HitAction::DpiStep(card_idx, -coarse_step),
                            });
                            if let (Some(rc), Some(fine)) = (row_rects.fine_minus, fine_step) {
                                hit_boxes.push(HitBox {
                                    rect: rc,
                                    action: HitAction::DpiStep(card_idx, -fine),
                                });
                            }
                            latest_edit_rect = Some(row_rects.edit);
                            if let (Some(rc), Some(fine)) = (row_rects.fine_plus, fine_step) {
                                hit_boxes.push(HitBox {
                                    rect: rc,
                                    action: HitAction::DpiStep(card_idx, fine),
                                });
                            }
                            hit_boxes.push(HitBox {
                                rect: row_rects.coarse_plus,
                                action: HitAction::DpiStep(card_idx, coarse_step),
                            });
                            hit_boxes.push(HitBox {
                                rect: row_rects.apply,
                                action: HitAction::DpiSubmit(card_idx),
                            });
                        }
                        ParamKind::Firmware => {}
                    }
                    cy += drawer_h;
                }
            }
        }

        y += ch + s(8);
    }

    hit_boxes.retain_mut(|hb| {
        hb.rect.top = hb.rect.top.max(0);
        hb.rect.bottom = hb.rect.bottom.min(footer_top);
        hb.rect.bottom > hb.rect.top
    });
    let edit_visible = latest_edit_rect.filter(|rc| rc.top >= 0 && rc.bottom <= footer_top);
    (hit_boxes, edit_visible)
}

const SETTINGS_BACK_PILL_W: i32 = 64;

/// Pure, deterministic builder for ALL clickable hit boxes inside `FlyoutView::Settings`.
/// Matches `paint_settings_view` 1-to-1 so clicks never hit stale coordinates before `WM_PAINT`.
fn build_settings_hit_boxes(
    prefs: FlyoutPrefs,
    win_w: i32,
    footer_top: i32,
    scroll_y: i32,
    dpi: u32,
) -> Vec<HitBox> {
    let mut hit_boxes = Vec::new();
    let s = |v: i32| scale_px(v, dpi);
    let pad_x = s(12);
    let y = s(12) - scroll_y;
    let ix0 = pad_x + s(14);
    let ix1 = win_w - pad_x - s(14);
    let mut cy = y + s(12);

    // Header back pill (`[← 返回]` / `[← Back]`)
    let header_h = s(SETTINGS_HEADER_H);
    let back_h = s(FOOTER_BTN_H);
    let back_top = cy + (header_h - back_h) / 2;
    hit_boxes.push(HitBox {
        rect: RECT {
            left: ix0,
            top: back_top,
            right: ix0 + s(SETTINGS_BACK_PILL_W),
            bottom: back_top + back_h,
        },
        action: HitAction::SwitchView(FlyoutView::Devices),
    });

    cy += header_h + s(10) + s(1) + s(12);

    let label_h = s(SETTINGS_SEC_LABEL_H);
    let label_gap = s(SETTINGS_SEC_LABEL_GAP);
    let pill_h = s(PILL_H);
    let gap_x = s(PILL_GAP_X);
    let sec_gap = s(SETTINGS_SEC_GAP);

    let mut push_row = |cy: &mut i32, actions: &[PrefAction]| {
        let py = *cy + label_h + label_gap;
        let rects = split_row_rects(ix0, ix1, py, pill_h, actions.len(), gap_x);
        for (&act, rc) in actions.iter().zip(rects) {
            hit_boxes.push(HitBox {
                rect: rc,
                action: HitAction::Pref(act),
            });
        }
        *cy = py + pill_h + sec_gap;
    };

    // 1. Display Mode
    push_row(
        &mut cy,
        &[
            PrefAction::DisplayMode(DisplayMode::TaskbarWidget),
            PrefAction::DisplayMode(DisplayMode::TrayIconOnly),
        ],
    );

    // 2. Widget Size (stays in place at constant height; clickable only in TaskbarWidget mode)
    if prefs.display_mode == DisplayMode::TaskbarWidget {
        push_row(
            &mut cy,
            &[
                PrefAction::WidgetSize(WidgetSize::Compact),
                PrefAction::WidgetSize(WidgetSize::Standard),
                PrefAction::WidgetSize(WidgetSize::Large),
            ],
        );
    } else {
        cy += label_h + label_gap + pill_h + sec_gap;
    }

    // 3. Polling Interval
    push_row(
        &mut cy,
        &[
            PrefAction::PollInterval(5),
            PrefAction::PollInterval(10),
            PrefAction::PollInterval(15),
        ],
    );

    // 4. Language (last segmented pill section -> divider -> 2 Win11 toggle rows)
    let py_lang = cy + label_h + label_gap;
    let lang_rects = split_row_rects(ix0, ix1, py_lang, pill_h, 2, gap_x);
    for (&act, rc) in [
        PrefAction::Language(Lang::Zh),
        PrefAction::Language(Lang::En),
    ]
    .iter()
    .zip(lang_rects)
    {
        hit_boxes.push(HitBox {
            rect: rc,
            action: HitAction::Pref(act),
        });
    }
    cy = py_lang + pill_h + s(12) + s(1) + s(8);

    // 5. Two full-width Win11 native Toggle Switch rows
    let row_h = s(SETTINGS_TOGGLE_ROW_H);
    let row_gap = s(SETTINGS_TOGGLE_ROW_GAP);
    for (idx, act) in [PrefAction::ToggleShowSleeping, PrefAction::ToggleAutostart]
        .into_iter()
        .enumerate()
    {
        let top = cy + (idx as i32) * (row_h + row_gap);
        hit_boxes.push(HitBox {
            rect: RECT {
                left: ix0 - s(4),
                top,
                right: ix1 + s(4),
                bottom: top + row_h,
            },
            action: HitAction::Pref(act),
        });
    }

    hit_boxes.retain_mut(|hb| {
        hb.rect.top = hb.rect.top.max(0);
        hb.rect.bottom = hb.rect.bottom.min(footer_top);
        hb.rect.bottom > hb.rect.top
    });
    hit_boxes
}

fn hit_test_boxes(hit_boxes: &[HitBox], x: i32, y: i32) -> Option<HitBox> {
    hit_boxes
        .iter()
        .rev()
        .find(|hb| pt_in_rect(hb.rect, x, y))
        .copied()
}

fn sync_state_hit_boxes(st: &mut FlyoutState, win_w: i32) {
    match st.view {
        FlyoutView::Devices => {
            let (boxes, edit_rc) = build_flyout_hit_boxes(
                &st.cards,
                st.expanded,
                win_w,
                st.viewport_h,
                st.scroll_y,
                st.dpi,
                st.lang,
            );
            st.hit_boxes = boxes;
            st.dpi_edit_rect = edit_rc;
        }
        FlyoutView::Settings => {
            st.hit_boxes =
                build_settings_hit_boxes(st.prefs, win_w, st.viewport_h, st.scroll_y, st.dpi);
            st.dpi_edit_rect = None;
        }
    }
}

/// Remaps an active `ExpandedSection` when `cards` refreshes or reorders (e.g., when a sleeping
/// mouse wakes up asynchronously) by matching the mouse's `device_key`.
fn remap_expanded_after_cards_update(
    old_cards: &[FlyoutCard],
    new_cards: &[FlyoutCard],
    old_expanded: Option<ExpandedSection>,
) -> Option<ExpandedSection> {
    let ex = old_expanded?;
    let key = old_cards.get(ex.card_idx)?.device_key.as_str();
    let new_idx = new_cards.iter().position(|c| c.device_key == key)?;
    if is_param_editable(&new_cards[new_idx], ex.kind) {
        Some(ExpandedSection {
            card_idx: new_idx,
            kind: ex.kind,
        })
    } else {
        None
    }
}

/// Renders the inline accordion drawer for `kind` directly under the active grid row,
/// populating `hit_boxes` and returning the vertical height consumed (in physical pixels).
#[allow(clippy::too_many_arguments)]
fn draw_expanded_drawer(
    hdc: HDC,
    f_pill: &FontPair,
    f_key: &FontPair,
    card: &FlyoutCard,
    card_idx: usize,
    kind: ParamKind,
    ix0: i32,
    ix1: i32,
    top_y: i32,
    hovered_action: Option<HitAction>,
    pressed_action: Option<HitAction>,
    dpi_edit_focused: bool,
    th: &FlyoutTheme,
    dpi: u32,
    lang: Lang,
    hit_boxes: &mut Vec<HitBox>,
) -> (i32, Option<RECT>) {
    let Some(info) = card.driver.as_ref() else {
        return (0, None);
    };
    let s = |v: i32| scale_px(v, dpi);
    let tr = i18n::strings(lang);
    let drawer_h = s(drawer_logical_height(card, kind));
    if drawer_h <= 0 {
        return (0, None);
    }

    // Borderless soft-tinted rounded surface separating the expanded controls cleanly from the card.
    let box_rc = RECT {
        left: ix0,
        top: top_y + s(DRAWER_TOP_GAP),
        right: ix1,
        bottom: top_y + drawer_h - s(DRAWER_BOT_GAP),
    };
    draw_round_box(hdc, box_rc, s(7), th.drawer_bg, th.drawer_bg);

    let dx0 = ix0 + s(DRAWER_INSET_X);
    let dx1 = ix1 - s(DRAWER_INSET_X);
    let pill_h = s(PILL_H);
    let gap_x = s(PILL_GAP_X);
    let gap_y = s(PILL_GAP_Y);
    let mut py = box_rc.top + s(DRAWER_PAD_TOP);
    let mut edit_rect_out = None;

    match kind {
        ParamKind::Polling => {
            let cur = info.polling_rate_hz;
            let rects = split_row_rects(dx0, dx1, py, pill_h, card.caps.polling_rates.len(), gap_x);
            for (&hz, rc) in card.caps.polling_rates.iter().zip(rects) {
                let action = HitAction::Write(card_idx, WriteParam::PollingRateHz(hz));
                let label = hz.to_string();
                draw_pill(
                    hdc,
                    f_pill,
                    rc,
                    &label,
                    cur == Some(hz),
                    hovered_action == Some(action),
                    th,
                    dpi,
                );
                hit_boxes.push(HitBox { rect: rc, action });
            }
        }
        ParamKind::Lod => {
            let cur_tenths = info.lod_mm.map(|mm| (mm * 10.0).round() as u8);
            let stops = &card.caps.lod_tenths_mm;
            if stops.len() > 6 {
                // Full 11-stop layout (e.g. Pulsar 3955 0.7..=1.7 mm): 2 compact rows (6 + 5).
                let row1 = &stops[..6];
                let row2 = &stops[6..];
                for (row_idx, slice) in [row1, row2].iter().enumerate() {
                    let row_y = py + (row_idx as i32) * (pill_h + gap_y);
                    // Keep uniform column width across both rows (6 columns wide) so row 2 aligns crisply.
                    let rects = split_row_rects(dx0, dx1, row_y, pill_h, 6, gap_x);
                    for (&t, &rc) in slice.iter().zip(rects.iter()) {
                        let action = HitAction::Write(card_idx, WriteParam::LodTenthsMm(t));
                        let label = format!("{:.1}mm", f32::from(t) / 10.0);
                        draw_pill(
                            hdc,
                            f_pill,
                            rc,
                            &label,
                            cur_tenths == Some(t),
                            hovered_action == Some(action),
                            th,
                            dpi,
                        );
                        hit_boxes.push(HitBox { rect: rc, action });
                    }
                }
            } else {
                let rects = split_row_rects(dx0, dx1, py, pill_h, stops.len(), gap_x);
                for (&t, rc) in stops.iter().zip(rects) {
                    let action = HitAction::Write(card_idx, WriteParam::LodTenthsMm(t));
                    let label = format!("{:.1} mm", f32::from(t) / 10.0);
                    draw_pill(
                        hdc,
                        f_pill,
                        rc,
                        &label,
                        cur_tenths == Some(t),
                        hovered_action == Some(action),
                        th,
                        dpi,
                    );
                    hit_boxes.push(HitBox { rect: rc, action });
                }
            }
        }
        ParamKind::Sleep => {
            let cur = info.sleep_secs;
            let mut opts = card.caps.sleep_secs.clone();
            if let Some(c) = cur
                && !opts.contains(&c)
                && c >= 10
                && c.is_multiple_of(10)
            {
                opts.push(c);
                opts.sort_unstable();
            }
            let rects = split_row_rects(dx0, dx1, py, pill_h, opts.len(), gap_x);
            for (secs, rc) in opts.into_iter().zip(rects) {
                let action = HitAction::Write(card_idx, WriteParam::SleepSecs(secs));
                let label = i18n::format_sleep_pill(secs);
                draw_pill(
                    hdc,
                    f_pill,
                    rc,
                    &label,
                    cur == Some(secs),
                    hovered_action == Some(action),
                    th,
                    dpi,
                );
                hit_boxes.push(HitBox { rect: rc, action });
            }
        }
        ParamKind::Debounce => {
            let cur = info.debounce_ms;
            let mut opts = card.caps.debounce_presets_ms.clone();
            if let Some(c) = cur
                && !opts.contains(&c)
                && c <= card.caps.debounce_max_ms
            {
                opts.push(c);
                opts.sort_unstable();
            }
            let show_unit = opts.len() <= 7;
            let rects = split_row_rects(dx0, dx1, py, pill_h, opts.len(), gap_x);
            for (ms, rc) in opts.into_iter().zip(rects) {
                let action = HitAction::Write(card_idx, WriteParam::DebounceMs(ms));
                let label = if show_unit {
                    format!("{ms}ms")
                } else {
                    ms.to_string()
                };
                draw_pill(
                    hdc,
                    f_pill,
                    rc,
                    &label,
                    cur == Some(ms),
                    hovered_action == Some(action),
                    th,
                    dpi,
                );
                hit_boxes.push(HitBox { rect: rc, action });
            }
        }
        ParamKind::Turbo20k => {
            let writable = card.caps.writable && card.caps.can_turbo_20k;
            let cur = info.turbo_20k;
            let rects = split_row_rects(dx0, dx1, py, pill_h, 2, gap_x);
            for ((val, label), rc) in [(false, tr.turbo_pill_off), (true, tr.turbo_pill_on)]
                .into_iter()
                .zip(rects)
            {
                if writable {
                    let action = HitAction::Write(card_idx, WriteParam::Turbo20k(val));
                    draw_pill(
                        hdc,
                        f_pill,
                        rc,
                        label,
                        cur == Some(val),
                        hovered_action == Some(action),
                        th,
                        dpi,
                    );
                    hit_boxes.push(HitBox { rect: rc, action });
                } else {
                    draw_pill_disabled(hdc, f_pill, rc, label, cur == Some(val), th, dpi);
                }
            }
            let hint_top = py + pill_h + s(DRAWER_HINT_GAP);
            let hint_rc = RECT {
                left: dx0,
                top: hint_top,
                right: dx1,
                bottom: hint_top + s(DRAWER_HINT_H),
            };
            let hint = if writable {
                if card.caps.turbo_links_perf_mode {
                    tr.turbo_hint_linked
                } else {
                    tr.turbo_hint_20k
                }
            } else {
                i18n::perf_lock_hint(
                    card.caps
                        .turbo_20k_lock
                        .unwrap_or(PerfLockReason::FirmwareUnsupported),
                    lang,
                )
            };
            draw_runs(
                hdc,
                f_key,
                hint,
                hint_rc,
                th.text_secondary,
                TextAlign::Left,
                true,
            );
        }
        ParamKind::Sensor => {
            let mut toggles: Vec<(&'static str, bool, WriteParam)> = Vec::with_capacity(3);
            if card.caps.can_motion_sync {
                let on = info.motion_sync.unwrap_or(false);
                toggles.push((tr.sensor_pill_ms, on, WriteParam::MotionSync(!on)));
            }
            if card.caps.can_angle_snapping {
                let on = info.angle_snapping.unwrap_or(false);
                toggles.push((tr.sensor_pill_angle, on, WriteParam::AngleSnapping(!on)));
            }
            if card.caps.can_ripple_control {
                let on = info.ripple_control.unwrap_or(false);
                toggles.push((tr.sensor_pill_ripple, on, WriteParam::RippleControl(!on)));
            }
            let rects = split_row_rects(dx0, dx1, py, pill_h, toggles.len(), gap_x);
            for ((label, is_on, param), rc) in toggles.into_iter().zip(rects) {
                let action = HitAction::Write(card_idx, param);
                draw_pill(
                    hdc,
                    f_pill,
                    rc,
                    label,
                    is_on,
                    hovered_action == Some(action),
                    th,
                    dpi,
                );
                hit_boxes.push(HitBox { rect: rc, action });
            }
        }
        ParamKind::Dpi => {
            let cur_stage = info.active_dpi_stage.unwrap_or(1);
            if let Some(stages) = info.dpi_stages.as_ref()
                && !stages.is_empty()
            {
                let per_row = if stages.len() <= 4 {
                    stages.len()
                } else {
                    stages.len().div_ceil(2)
                };
                for (row_idx, chunk) in stages.chunks(per_row).enumerate() {
                    let rects = split_row_rects(dx0, dx1, py, pill_h, per_row, gap_x);
                    for (col_idx, (&dpi_val, &rc)) in chunk.iter().zip(rects.iter()).enumerate() {
                        let stage_1based = (row_idx * per_row + col_idx + 1) as u8;
                        let action =
                            HitAction::Write(card_idx, WriteParam::ActiveDpiStage(stage_1based));
                        let label = dpi_val.to_string();
                        draw_pill(
                            hdc,
                            f_pill,
                            rc,
                            &label,
                            cur_stage == stage_1based,
                            hovered_action == Some(action),
                            th,
                            dpi,
                        );
                        hit_boxes.push(HitBox { rect: rc, action });
                    }
                    py += pill_h + gap_y;
                }
            }

            // Symmetric Fluent stepper row:
            // - 1-DPI sensors: `[-10] [-1] [EDIT] [+1] [+10]  [✓]`
            // - 10/50-step sensors: `[-10/-50] [EDIT] [+10/+50]  [✓]`
            let coarse_step = card.caps.dpi_button_step.max(10) as i32;
            let fine_step = card.caps.dpi_fine_step.map(|v| v as i32);
            let row_rects = dpi_adjust_row_rects(dx0, dx1, py, pill_h, fine_step.is_some(), dpi);

            let mut draw_step_pill = |rc: RECT, delta: i32| {
                let label = if delta > 0 {
                    format!("+{delta}")
                } else {
                    delta.to_string()
                };
                let act = HitAction::DpiStep(card_idx, delta);
                draw_pill(
                    hdc,
                    f_pill,
                    rc,
                    &label,
                    pressed_action == Some(act),
                    hovered_action == Some(act),
                    th,
                    dpi,
                );
                hit_boxes.push(HitBox {
                    rect: rc,
                    action: act,
                });
            };

            draw_step_pill(row_rects.coarse_minus, -coarse_step);
            if let (Some(rc), Some(fine)) = (row_rects.fine_minus, fine_step) {
                draw_step_pill(rc, -fine);
            }

            draw_fluent_edit_box(hdc, row_rects.edit, dpi_edit_focused, th, dpi);
            edit_rect_out = Some(row_rects.edit);

            if let (Some(rc), Some(fine)) = (row_rects.fine_plus, fine_step) {
                draw_step_pill(rc, fine);
            }
            draw_step_pill(row_rects.coarse_plus, coarse_step);

            let apply_act = HitAction::DpiSubmit(card_idx);
            let apply_hov = hovered_action == Some(apply_act);
            let apply_radius = s(6).max(4);
            let (afill, afg) = if apply_hov {
                (th.accent_blue, th.pill_active_fg)
            } else {
                (th.badge_blue_bg, th.accent_blue)
            };
            draw_round_box(hdc, row_rects.apply, apply_radius, afill, afill);
            draw_checkmark(hdc, row_rects.apply, afg, dpi);
            hit_boxes.push(HitBox {
                rect: row_rects.apply,
                action: apply_act,
            });
        }
        ParamKind::Firmware => {}
    }

    (drawer_h, edit_rect_out)
}

fn destroy_dpi_edit(st: &mut FlyoutState) {
    if let Some(host) = st.dpi_edit.take() {
        unsafe {
            if !host.hwnd.0.is_null() && IsWindow(Some(host.hwnd)).as_bool() {
                if let Some(orig) = host.orig_wndproc {
                    SetWindowLongPtrW(host.hwnd, GWLP_WNDPROC, orig as usize as isize);
                }
                SetWindowLongPtrW(host.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(host.hwnd);
            }
        }
        // `host.font` and `host.bg_brush` drop immediately here (zero GDI leaks).
    }
    st.dpi_edit_rect = None;
    st.dpi_edit_focused = false;
}

fn measure_font_metrics(font: HGDIOBJ) -> TEXTMETRICW {
    unsafe {
        let dc = OwnedDc(CreateCompatibleDC(None));
        let old = SelectObject(dc.0, font);
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc.0, &mut tm);
        SelectObject(dc.0, old);
        tm
    }
}

/// Computes the exact child `EDIT` window rect inside `outer_rc` using real `TEXTMETRICW`
/// height and internal leading so digits align optically with `-10` / `+10` without covering
/// the bottom 2px Win11 Fluent focus bar.
fn compute_dpi_edit_inner_rect(outer_rc: RECT, tm: &TEXTMETRICW, dpi: u32) -> (i32, i32, i32, i32) {
    let s = |v: i32| scale_px(v, dpi);
    let outer_h = outer_rc.bottom - outer_rc.top;
    let bottom_reserve = s(2).max(2);
    let max_inner_h = (outer_h - bottom_reserve - 2).max(12);
    let inner_h = tm.tmHeight.max(12).min(max_inner_h);
    let optical_nudge = if tm.tmInternalLeading >= 2 { 1 } else { 0 };
    let usable_h = outer_h - bottom_reserve;
    let raw_y = outer_rc.top + (usable_h - inner_h) / 2 - optical_nudge;
    let max_y = outer_rc.bottom - bottom_reserve - inner_h;
    let inner_y = raw_y.min(max_y).max(outer_rc.top + 1);
    let inner_x = outer_rc.left + s(6);
    let inner_w = (outer_rc.right - outer_rc.left - s(12)).max(16);
    (inner_x, inner_y, inner_w, inner_h)
}

unsafe extern "system" fn dpi_edit_subclass_proc(
    edit_hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let parent = HWND(unsafe { GetWindowLongPtrW(edit_hwnd, GWLP_USERDATA) } as *mut c_void);
    let orig = if !parent.0.is_null() {
        let st_ptr = unsafe { GetWindowLongPtrW(parent, GWLP_USERDATA) as *const FlyoutState };
        if !st_ptr.is_null() {
            unsafe { (*st_ptr).dpi_edit.as_ref().and_then(|h| h.orig_wndproc) }
        } else {
            None
        }
    } else {
        None
    };

    match msg {
        WM_GETDLGCODE => return LRESULT(DLGC_WANTALLKEYS as isize),
        WM_SETFOCUS | WM_KILLFOCUS => {
            if !parent.0.is_null() {
                let st_ptr =
                    unsafe { GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut FlyoutState };
                if !st_ptr.is_null() {
                    unsafe {
                        (*st_ptr).dpi_edit_focused = msg == WM_SETFOCUS;
                        let _ = InvalidateRect(Some(parent), None, false);
                    }
                }
            }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_RETURN.0 {
                if !parent.0.is_null() {
                    unsafe {
                        let _ =
                            PostMessageW(Some(parent), WM_FLYOUT_SUBMIT_DPI, WPARAM(0), LPARAM(0));
                    }
                }
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                if !parent.0.is_null() {
                    unsafe {
                        let _ = DestroyWindow(parent);
                    }
                }
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            let ch = wparam.0 as u32;
            if ch == 0x0D || ch == 0x1B {
                // Swallow CR/ESC character chime in single-line EDIT.
                return LRESULT(0);
            }
        }
        WM_MOUSEWHEEL if !parent.0.is_null() => {
            unsafe {
                let _ = SendMessageW(parent, WM_MOUSEWHEEL, Some(wparam), Some(lparam));
            }
            return LRESULT(0);
        }
        _ => {}
    }

    unsafe { CallWindowProcW(orig, edit_hwnd, msg, wparam, lparam) }
}

fn read_dpi_edit_value(st: &FlyoutState) -> Option<u32> {
    let host = st.dpi_edit.as_ref()?;
    if host.hwnd.0.is_null() {
        return None;
    }
    let mut buf = [0u16; 16];
    let len = unsafe { GetWindowTextW(host.hwnd, &mut buf) };
    if len <= 0 {
        return None;
    }
    let text = String::from_utf16_lossy(&buf[..len as usize]);
    text.trim().parse::<u32>().ok()
}

fn set_dpi_edit_text(edit_hwnd: HWND, dpi_val: u32) {
    let wide = i18n::to_wide_null(&dpi_val.to_string());
    unsafe {
        let _ = SetWindowTextW(edit_hwnd, PCWSTR(wide.as_ptr()));
    }
}

/// Ensures the dynamic child `EDIT` control exists ONLY when the DPI drawer is open,
/// matches the current theme & DPI scale, and is positioned accurately inside `edit_outer_rc`.
fn sync_dpi_edit(parent_hwnd: HWND, st: &mut FlyoutState, reset_text: bool, focus_edit: bool) {
    if st.view != FlyoutView::Devices {
        destroy_dpi_edit(st);
        return;
    }
    let Some(ExpandedSection {
        card_idx,
        kind: ParamKind::Dpi,
    }) = st.expanded
    else {
        destroy_dpi_edit(st);
        return;
    };

    let fw = scale_px(FLYOUT_LOGICAL_WIDTH, st.dpi);
    let Some(outer_rc) =
        locate_dpi_edit_rect(&st.cards, st.expanded, fw, st.scroll_y, st.dpi, st.lang)
    else {
        destroy_dpi_edit(st);
        return;
    };
    let footer_top = st.viewport_h;
    let visible = outer_rc.top >= 0 && outer_rc.bottom <= footer_top;
    st.dpi_edit_rect = if visible { Some(outer_rc) } else { None };

    let s = |v: i32| scale_px(v, st.dpi);
    let font_px = s(EDIT_LATIN_PX);

    let need_create = st
        .dpi_edit
        .as_ref()
        .is_none_or(|h| h.card_idx != card_idx || !unsafe { IsWindow(Some(h.hwnd)).as_bool() });

    if need_create {
        destroy_dpi_edit(st);
        st.dpi_edit_rect = if visible { Some(outer_rc) } else { None };
        let th = flyout_theme(st.light);
        let font = make_cleartype_font(w!("Segoe UI Variable Text"), font_px, FW_MEDIUM.0 as i32);
        let tm = measure_font_metrics(font.0);
        let (inner_x, inner_y, inner_w, inner_h) =
            compute_dpi_edit_inner_rect(outer_rc, &tm, st.dpi);
        let hinst: HINSTANCE = unsafe {
            GetModuleHandleW(None)
                .map(HINSTANCE::from)
                .unwrap_or_default()
        };
        let mut style = WS_CHILD | WINDOW_STYLE((ES_NUMBER | ES_CENTER | ES_AUTOHSCROLL) as u32);
        if visible {
            style |= WS_VISIBLE;
        }
        let created = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                style,
                inner_x,
                inner_y,
                inner_w,
                inner_h,
                Some(parent_hwnd),
                None,
                Some(hinst),
                None,
            )
        };
        let Ok(edit_hwnd) = created else {
            return;
        };

        let bg_brush = OwnedGdiObj(HGDIOBJ(unsafe { CreateSolidBrush(th.edit_bg).0 }));

        unsafe {
            SendMessageW(
                edit_hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0.0 as usize)),
                Some(LPARAM(1)),
            );
            SendMessageW(edit_hwnd, EM_SETLIMITTEXT, Some(WPARAM(5)), Some(LPARAM(0)));
            SetWindowLongPtrW(edit_hwnd, GWLP_USERDATA, parent_hwnd.0 as isize);
            let prev_raw = SetWindowLongPtrW(
                edit_hwnd,
                GWLP_WNDPROC,
                dpi_edit_subclass_proc as *const () as usize as isize,
            );
            let orig_wndproc: WNDPROC = if prev_raw != 0 {
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                >(prev_raw))
            } else {
                None
            };
            st.dpi_edit = Some(DpiEditHost {
                hwnd: edit_hwnd,
                card_idx,
                orig_wndproc,
                _font: font,
                bg_brush,
            });
        }
        if let Some(active_dpi) = st
            .cards
            .get(card_idx)
            .and_then(|c| c.driver.as_ref())
            .and_then(|d| d.active_dpi)
        {
            set_dpi_edit_text(edit_hwnd, active_dpi);
        }
        if focus_edit && visible {
            st.suppress_deactivate = true;
            unsafe {
                let _ = SetFocus(Some(edit_hwnd));
                SendMessageW(edit_hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
            st.suppress_deactivate = false;
        }
    } else if let Some(host) = st.dpi_edit.as_mut() {
        let th = flyout_theme(st.light);
        let tm = measure_font_metrics(host._font.0);
        let (inner_x, inner_y, inner_w, inner_h) =
            compute_dpi_edit_inner_rect(outer_rc, &tm, st.dpi);
        host.bg_brush = OwnedGdiObj(HGDIOBJ(unsafe { CreateSolidBrush(th.edit_bg).0 }));
        let edit_hwnd = host.hwnd;
        if reset_text
            && let Some(active_dpi) = st
                .cards
                .get(card_idx)
                .and_then(|c| c.driver.as_ref())
                .and_then(|d| d.active_dpi)
        {
            set_dpi_edit_text(edit_hwnd, active_dpi);
        }
        if visible {
            unsafe {
                let _ = MoveWindow(edit_hwnd, inner_x, inner_y, inner_w, inner_h, true);
                let _ = ShowWindow(edit_hwnd, SW_SHOWNA);
            }
        } else {
            if st.dpi_edit_focused {
                st.dpi_edit_focused = false;
                st.suppress_deactivate = true;
                unsafe {
                    let _ = SetFocus(Some(parent_hwnd));
                }
                st.suppress_deactivate = false;
            }
            unsafe {
                let _ = ShowWindow(edit_hwnd, SW_HIDE);
            }
        }
    }
}

fn relayout_flyout(
    hwnd: HWND,
    st: &mut FlyoutState,
    reset_edit_text: bool,
    focus_edit: bool,
    ensure_expanded_visible: bool,
) {
    // Collapse if the expanded card/param is no longer editable.
    if let Some(ex) = st.expanded
        && st
            .cards
            .get(ex.card_idx)
            .is_none_or(|c| !is_param_editable(c, ex.kind))
    {
        st.expanded = None;
    }

    let work = work_area_for_anchor(st.anchor);
    let metrics = compute_flyout_metrics_for_view(
        st.view,
        &st.cards,
        st.expanded,
        st.prefs,
        work,
        st.dpi,
        st.lang,
    );
    st.max_scroll = metrics.max_scroll;
    st.viewport_h = metrics.viewport_height;
    if st.view == FlyoutView::Devices
        && ensure_expanded_visible
        && let Some((row_top, drawer_bot)) =
            locate_expanded_drawer_span(&st.cards, st.expanded, st.dpi, st.lang)
    {
        let pad = scale_px(8, st.dpi);
        if drawer_bot - st.scroll_y > metrics.viewport_height {
            st.scroll_y = drawer_bot - metrics.viewport_height + pad;
        }
        if row_top - st.scroll_y < pad {
            st.scroll_y = row_top - pad;
        }
    }
    st.scroll_y = st.scroll_y.clamp(0, st.max_scroll);

    let (fx, fy) = compute_flyout_position(st.anchor, work, metrics.width, metrics.height, st.dpi);
    st.suppress_deactivate = true;
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            fx,
            fy,
            metrics.width,
            metrics.height,
            SWP_NOACTIVATE,
        );
    }
    sync_state_hit_boxes(st, metrics.width);
    sync_dpi_edit(hwnd, st, reset_edit_text, focus_edit);
    st.suppress_deactivate = false;
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn handle_mouse_wheel(hwnd: HWND, st: &mut FlyoutState, wparam: WPARAM) {
    if st.max_scroll <= 0 {
        return;
    }
    let delta = ((wparam.0 >> 16) as u16) as i16;
    if delta == 0 {
        return;
    }
    let step = scale_px(48, st.dpi).max(16);
    let raw = -(i32::from(delta) * step) / 120;
    let offset = if raw == 0 {
        if delta > 0 { -1 } else { 1 }
    } else {
        raw
    };
    let next = (st.scroll_y + offset).clamp(0, st.max_scroll);
    if next != st.scroll_y {
        cancel_dpi_hold(hwnd, st);
        st.scroll_y = next;
        st.hovered_action = None;
        sync_state_hit_boxes(st, scale_px(FLYOUT_LOGICAL_WIDTH, st.dpi));
        st.suppress_deactivate = true;
        sync_dpi_edit(hwnd, st, false, false);
        st.suppress_deactivate = false;
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn cancel_dpi_hold(hwnd: HWND, st: &mut FlyoutState) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_DPI_REPEAT_ID);
    }
    if st.dpi_hold.take().is_some() {
        unsafe {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn cancel_dpi_debounce(hwnd: HWND, st: &mut FlyoutState) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_DPI_DEBOUNCE_ID);
    }
    st.dpi_pending_commit = None;
}

fn schedule_dpi_debounce(hwnd: HWND, st: &FlyoutState) {
    if st.dpi_pending_commit.is_some() {
        unsafe {
            let _ = SetTimer(
                Some(hwnd),
                TIMER_DPI_DEBOUNCE_ID,
                DPI_COMMIT_DEBOUNCE_MS,
                None,
            );
        }
    }
}

/// Immediately updates the DPI `EDIT` box by `delta` (strictly clamped to sensor bounds) and
/// queues a debounced write without sending any HID packet yet (protecting mouse flash).
fn apply_dpi_step_preview(st: &mut FlyoutState, card_idx: usize, delta: i32) {
    let Some(card) = st.cards.get(card_idx) else {
        return;
    };
    if !card.caps.can_edit_dpi {
        return;
    }
    let Some(info) = card.driver.as_ref() else {
        return;
    };
    if info.active_dpi_stage.is_none() {
        return;
    }
    let sensor = info.sensor_kind.unwrap_or(SensorKind::Pulsar3955);
    let base = read_dpi_edit_value(st).or(info.active_dpi).unwrap_or(800);
    let next = step_dpi_for_device(card.protocol, sensor, base, delta);
    if let Some(host) = st.dpi_edit.as_ref() {
        set_dpi_edit_text(host.hwnd, next);
    }
    st.dpi_pending_commit = Some((card_idx, next));
}

/// Flushes a debounced DPI value into one coalesced HID write once stepping has settled.
fn flush_dpi_pending_commit(hwnd: HWND, st: &mut FlyoutState) {
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_DPI_DEBOUNCE_ID);
    }
    let Some((card_idx, target_dpi)) = st.dpi_pending_commit.take() else {
        return;
    };
    let Some(card) = st.cards.get(card_idx) else {
        return;
    };
    let Some(info) = card.driver.as_ref() else {
        return;
    };
    let Some(stage) = info.active_dpi_stage else {
        return;
    };
    let sensor = info.sensor_kind.unwrap_or(SensorKind::Pulsar3955);
    let aligned = align_dpi_for_device(card.protocol, sensor, target_dpi);
    // Skip redundant Flash write if the user stepped back to the hardware's current value.
    if info.active_dpi == Some(aligned) {
        return;
    }
    if st.writing {
        // Re-arm briefly so the latest stepped target is never dropped if a write is in flight.
        st.dpi_pending_commit = Some((card_idx, aligned));
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_DPI_DEBOUNCE_ID, 100, None);
        }
        return;
    }
    st.collapse_after_write = false;
    queue_write_param(
        hwnd,
        st,
        card_idx,
        WriteParam::DpiStageValue {
            stage,
            dpi: aligned,
        },
    );
}

fn queue_write_param(hwnd: HWND, st: &mut FlyoutState, card_idx: usize, param: WriteParam) {
    if st.writing {
        return;
    }
    let Some(card) = st.cards.get(card_idx) else {
        return;
    };
    if !card.caps.writable || st.owner_hwnd.0.is_null() {
        return;
    }
    let tr = i18n::strings(st.lang);
    st.writing = true;
    st.feedback = Some(WriteFeedback {
        text: tr.flyout_writing.to_string(),
        tone: FeedbackTone::Info,
    });
    st.pending_write = Some(PendingWrite {
        device_key: card.device_key.clone(),
        hid_path: card.hid_path.clone(),
        device_index: card.device_index,
        vid_pid: card.vid_pid,
        connection: card.connection,
        param,
        driver_hint: card.driver.clone(),
    });
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_FEEDBACK_ID);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = PostMessageW(
            Some(st.owner_hwnd),
            WM_FLYOUT_WRITE,
            WPARAM(hwnd.0 as usize),
            LPARAM(0),
        );
    }
}

fn submit_dpi_from_edit(hwnd: HWND, st: &mut FlyoutState, card_idx: usize) {
    cancel_dpi_hold(hwnd, st);
    cancel_dpi_debounce(hwnd, st);
    if st.writing {
        // If a write is already in flight (e.g. just triggered by debounce), collapse once it saves.
        st.collapse_after_write = true;
        return;
    }
    let Some(card) = st.cards.get(card_idx) else {
        return;
    };
    if !card.caps.can_edit_dpi {
        return;
    }
    let Some(info) = card.driver.as_ref() else {
        return;
    };
    let Some(stage) = info.active_dpi_stage else {
        return;
    };
    let sensor = info.sensor_kind.unwrap_or(SensorKind::Pulsar3955);
    let Some(raw_val) = read_dpi_edit_value(st) else {
        // Restore current DPI text if input was empty/invalid.
        if let (Some(host), Some(cur)) = (st.dpi_edit.as_ref(), info.active_dpi) {
            set_dpi_edit_text(host.hwnd, cur);
        }
        return;
    };
    let aligned = align_dpi_for_device(card.protocol, sensor, raw_val);
    if let Some(host) = st.dpi_edit.as_ref() {
        set_dpi_edit_text(host.hwnd, aligned);
    }
    if info.active_dpi == Some(aligned) {
        // Value already matches hardware: treat `[✓]` / `Enter` as "Done editing" and collapse cleanly.
        st.collapse_after_write = false;
        st.expanded = None;
        st.hovered_action = None;
        relayout_flyout(hwnd, st, false, false, false);
        return;
    }
    st.collapse_after_write = true;
    queue_write_param(
        hwnd,
        st,
        card_idx,
        WriteParam::DpiStageValue {
            stage,
            dpi: aligned,
        },
    );
}

/// Switches the flyout cleanly between `Devices` and `Settings` views in place.
fn switch_state_view(hwnd: HWND, st: &mut FlyoutState, target: FlyoutView) {
    if st.view == target {
        return;
    }
    cancel_dpi_hold(hwnd, st);
    cancel_dpi_debounce(hwnd, st);
    st.scroll_y = 0;
    st.hovered_action = None;
    st.refresh_hovered = false;
    st.lang_hovered = false;
    st.settings_hovered = false;
    if target == FlyoutView::Settings {
        st.expanded = None;
        destroy_dpi_edit(st);
    }
    st.view = target;
    relayout_flyout(hwnd, st, false, false, false);
}

/// Applies a Settings view pill click optimistically so the UI responds in 0ms and resizes
/// smoothly (e.g. hiding/showing Widget Size), while notifying `TrayApp` to persist & sync.
fn apply_pref_click(hwnd: HWND, st: &mut FlyoutState, action: PrefAction) {
    match action {
        PrefAction::DisplayMode(m) => {
            if st.prefs.display_mode == m {
                return;
            }
            st.prefs.display_mode = m;
            // Pre-arm deactivation guard before mode switch triggers SetParent/NIM_ADD/NIM_DELETE.
            st.deactivate_guard_until_ms = unsafe { GetTickCount64() }.saturating_add(450);
        }
        PrefAction::WidgetSize(sz) => {
            if st.prefs.widget_size == sz {
                return;
            }
            st.prefs.widget_size = sz;
        }
        PrefAction::PollInterval(mins) => {
            if st.prefs.poll_interval_mins == mins {
                return;
            }
            st.prefs.poll_interval_mins = mins;
        }
        PrefAction::Language(lang) => {
            if st.prefs.language == lang {
                return;
            }
            st.prefs.language = lang;
            st.lang = lang;
        }
        PrefAction::ToggleShowSleeping => {
            st.prefs.show_sleeping = !st.prefs.show_sleeping;
        }
        PrefAction::ToggleAutostart => {
            st.prefs.autostart = !st.prefs.autostart;
        }
    }
    st.pending_prefs.push(action);
    st.hovered_action = None;
    if !st.owner_hwnd.0.is_null() {
        unsafe {
            let _ = PostMessageW(
                Some(st.owner_hwnd),
                WM_FLYOUT_PREF_CHANGE,
                WPARAM(hwnd.0 as usize),
                LPARAM(0),
            );
        }
    }
    relayout_flyout(hwnd, st, false, false, false);
}

/// Renders the built-in Win11 Fluent Settings card:
/// - Top header with a single compact `[← 返回]` pill + refined Medium-weight `偏好设置` title.
/// - 4 clean segmented pill rows (`Widget Size` stays softly disabled in place in Tray-only mode).
/// - Subtle divider + 2 Win11 native Toggle Switch rows (4x supersampled anti-aliased capsules).
#[allow(clippy::too_many_arguments)]
fn paint_settings_view(
    hdc: HDC,
    f_val: &FontPair,
    f_key: &FontPair,
    f_pill: &FontPair,
    state: &mut FlyoutState,
    w: i32,
    th: &FlyoutTheme,
) {
    let dpi = state.dpi;
    let lang = state.lang;
    let tr = i18n::strings(lang);
    let s = |v: i32| scale_px(v, dpi);
    let pad_x = s(12);
    let y = s(12) - state.scroll_y;
    let ch = s(settings_card_logical_height());
    let card_rc = RECT {
        left: pad_x,
        top: y,
        right: w - pad_x,
        bottom: y + ch,
    };
    draw_round_box(hdc, card_rc, s(7), th.card_bg, th.card_border);

    let ix0 = card_rc.left + s(14);
    let ix1 = card_rc.right - s(14);
    let mut cy = card_rc.top + s(12);

    // Header: single `[← 返回]` pill + refined segmented Medium title (never heavy bold YaHei)
    let header_h = s(SETTINGS_HEADER_H);
    let back_h = s(FOOTER_BTN_H);
    let back_top = cy + (header_h - back_h) / 2;
    let back_rc = RECT {
        left: ix0,
        top: back_top,
        right: ix0 + s(SETTINGS_BACK_PILL_W),
        bottom: back_top + back_h,
    };
    let back_act = HitAction::SwitchView(FlyoutView::Devices);
    draw_pill(
        hdc,
        f_pill,
        back_rc,
        tr.flyout_back_btn,
        false,
        state.hovered_action == Some(back_act),
        th,
        dpi,
    );
    state.hit_boxes.push(HitBox {
        rect: back_rc,
        action: back_act,
    });

    let title_rc = RECT {
        left: back_rc.right + s(10),
        top: cy,
        right: ix1,
        bottom: cy + header_h,
    };
    draw_runs(
        hdc,
        f_val,
        tr.menu_preferences,
        title_rc,
        th.text_primary,
        TextAlign::Left,
        true,
    );
    cy += header_h + s(10);

    // Subtle divider beneath header
    let draw_divider = |top_y: i32| unsafe {
        let div_brush = OwnedGdiObj(HGDIOBJ(CreateSolidBrush(th.divider).0));
        let div_rc = RECT {
            left: ix0,
            top: top_y,
            right: ix1,
            bottom: top_y + s(1).max(1),
        };
        let _ = FillRect(
            hdc,
            &div_rc,
            windows::Win32::Graphics::Gdi::HBRUSH(div_brush.0.0),
        );
    };
    draw_divider(cy);
    cy += s(1) + s(12);

    let label_h = s(SETTINGS_SEC_LABEL_H);
    let label_gap = s(SETTINGS_SEC_LABEL_GAP);
    let pill_h = s(PILL_H);
    let gap_x = s(PILL_GAP_X);
    let sec_gap = s(SETTINGS_SEC_GAP);
    let hovered = state.hovered_action;

    let draw_section = |cy: &mut i32,
                        heading: &str,
                        enabled: bool,
                        items: &[(&str, bool, PrefAction)],
                        boxes: &mut Vec<HitBox>,
                        trailing_gap: i32| {
        let lbl_rc = RECT {
            left: ix0,
            top: *cy,
            right: ix1,
            bottom: *cy + label_h,
        };
        draw_runs(
            hdc,
            f_key,
            heading,
            lbl_rc,
            if enabled {
                th.text_secondary
            } else {
                th.text_disabled
            },
            TextAlign::Left,
            false,
        );
        let py = *cy + label_h + label_gap;
        let rects = split_row_rects(ix0, ix1, py, pill_h, items.len(), gap_x);
        for (&(label, active, pref_act), rc) in items.iter().zip(rects) {
            if enabled {
                let act = HitAction::Pref(pref_act);
                draw_pill(
                    hdc,
                    f_pill,
                    rc,
                    label,
                    active,
                    hovered == Some(act),
                    th,
                    dpi,
                );
                boxes.push(HitBox {
                    rect: rc,
                    action: act,
                });
            } else {
                draw_pill_disabled(hdc, f_pill, rc, label, active, th, dpi);
            }
        }
        *cy = py + pill_h + trailing_gap;
    };

    // 1. Display Mode
    draw_section(
        &mut cy,
        tr.menu_display_mode,
        true,
        &[
            (
                tr.menu_mode_widget,
                state.prefs.display_mode == DisplayMode::TaskbarWidget,
                PrefAction::DisplayMode(DisplayMode::TaskbarWidget),
            ),
            (
                tr.menu_mode_tray,
                state.prefs.display_mode == DisplayMode::TrayIconOnly,
                PrefAction::DisplayMode(DisplayMode::TrayIconOnly),
            ),
        ],
        &mut state.hit_boxes,
        sec_gap,
    );

    // 2. Widget Size (always stays in place; softly disabled & non-clickable in Tray-only mode)
    let widget_size_enabled = state.prefs.display_mode == DisplayMode::TaskbarWidget;
    draw_section(
        &mut cy,
        tr.menu_widget_size,
        widget_size_enabled,
        &[
            (
                tr.menu_size_compact,
                state.prefs.widget_size == WidgetSize::Compact,
                PrefAction::WidgetSize(WidgetSize::Compact),
            ),
            (
                tr.menu_size_standard,
                state.prefs.widget_size == WidgetSize::Standard,
                PrefAction::WidgetSize(WidgetSize::Standard),
            ),
            (
                tr.menu_size_large,
                state.prefs.widget_size == WidgetSize::Large,
                PrefAction::WidgetSize(WidgetSize::Large),
            ),
        ],
        &mut state.hit_boxes,
        sec_gap,
    );

    // 3. Polling Interval
    draw_section(
        &mut cy,
        tr.menu_poll_interval,
        true,
        &[
            (
                tr.menu_poll_5,
                state.prefs.poll_interval_mins == 5,
                PrefAction::PollInterval(5),
            ),
            (
                tr.menu_poll_10,
                state.prefs.poll_interval_mins == 10,
                PrefAction::PollInterval(10),
            ),
            (
                tr.menu_poll_15,
                state.prefs.poll_interval_mins == 15,
                PrefAction::PollInterval(15),
            ),
        ],
        &mut state.hit_boxes,
        sec_gap,
    );

    // 4. Language
    draw_section(
        &mut cy,
        tr.flyout_settings_language,
        true,
        &[
            (
                tr.menu_lang_zh,
                state.prefs.language == Lang::Zh,
                PrefAction::Language(Lang::Zh),
            ),
            (
                tr.menu_lang_en,
                state.prefs.language == Lang::En,
                PrefAction::Language(Lang::En),
            ),
        ],
        &mut state.hit_boxes,
        s(12),
    );

    // Subtle divider before Win11 native Toggle Switch rows
    draw_divider(cy);
    cy += s(1) + s(8);

    // 5. Two Win11 native Toggle Switch rows (label on left + 4x anti-aliased switch on right)
    let row_h = s(SETTINGS_TOGGLE_ROW_H);
    let row_gap = s(SETTINGS_TOGGLE_ROW_GAP);
    let sw_w = s(SETTINGS_TOGGLE_W);
    let sw_h = s(SETTINGS_TOGGLE_H);
    for (idx, (label, checked, pref_act)) in [
        (
            tr.menu_show_sleeping,
            state.prefs.show_sleeping,
            PrefAction::ToggleShowSleeping,
        ),
        (
            tr.menu_autostart,
            state.prefs.autostart,
            PrefAction::ToggleAutostart,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let top = cy + (idx as i32) * (row_h + row_gap);
        let row_hit_rc = RECT {
            left: ix0 - s(4),
            top,
            right: ix1 + s(4),
            bottom: top + row_h,
        };
        let act = HitAction::Pref(pref_act);
        let is_hov = hovered == Some(act);
        if is_hov {
            draw_round_box(hdc, row_hit_rc, s(6), th.cell_hover_bg, th.cell_hover_bg);
        }

        let sw_top = top + (row_h - sw_h) / 2;
        let sw_rc = RECT {
            left: ix1 - sw_w,
            top: sw_top,
            right: ix1,
            bottom: sw_top + sw_h,
        };
        let lbl_rc = RECT {
            left: ix0,
            top,
            right: sw_rc.left - s(10),
            bottom: top + row_h,
        };
        draw_runs(
            hdc,
            f_val,
            label,
            lbl_rc,
            th.text_primary,
            TextAlign::Left,
            true,
        );
        draw_toggle_switch(hdc, sw_rc, checked, is_hov, state.light);
        state.hit_boxes.push(HitBox {
            rect: row_hit_rc,
            action: act,
        });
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
    let lang = state.lang;
    let tr = i18n::strings(lang);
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
        let f_title = FontPair::new(
            mem.0,
            s(TITLE_CJK_PX),
            s(TITLE_LATIN_PX),
            FW_SEMIBOLD.0 as i32,
        );
        let f_pct = make_cleartype_font(w!("Segoe UI Variable Text"), s(20), FW_SEMIBOLD.0 as i32);
        let f_sub = FontPair::new(mem.0, s(SUB_CJK_PX), s(SUB_LATIN_PX), FW_REGULAR.0 as i32);
        let f_badge = FontPair::new(
            mem.0,
            s(BADGE_CJK_PX),
            s(BADGE_LATIN_PX),
            FW_MEDIUM.0 as i32,
        );
        let f_key = FontPair::new(mem.0, s(KEY_CJK_PX), s(KEY_LATIN_PX), FW_REGULAR.0 as i32);
        let f_val = FontPair::new(mem.0, s(VAL_CJK_PX), s(VAL_LATIN_PX), FW_MEDIUM.0 as i32);
        let f_pill = FontPair::new(mem.0, s(PILL_CJK_PX), s(PILL_LATIN_PX), FW_MEDIUM.0 as i32);

        state.hit_boxes.clear();
        let mut latest_edit_rect: Option<RECT> = None;

        let footer_h = s(footer_logical_height(state.view));
        let footer_top = (h - footer_h).max(0);
        state.viewport_h = footer_top;

        // Clip scrollable card list strictly above the fixed bottom footer bar.
        let clip_rgn = OwnedGdiObj(HGDIOBJ(CreateRectRgn(0, 0, w, footer_top).0));
        let _ = SelectClipRgn(mem.0, Some(HRGN(clip_rgn.0.0)));

        let pad_x = s(12);
        let mut y = s(12) - state.scroll_y;

        if state.view == FlyoutView::Settings {
            paint_settings_view(mem.0, &f_val, &f_key, &f_pill, state, w, &th);
        } else if state.cards.is_empty() {
            let card_rc = RECT {
                left: pad_x,
                top: y,
                right: w - pad_x,
                bottom: y + s(68),
            };
            draw_round_box(mem.0, card_rc, s(6), th.card_bg, th.card_border);
            draw_runs(
                mem.0,
                &f_val,
                tr.flyout_empty,
                card_rc,
                th.text_secondary,
                TextAlign::Center,
                true,
            );
        } else {
            for (card_idx, card) in state.cards.iter().enumerate() {
                let ch = s(card_logical_height(card, card_idx, state.expanded, lang));
                if y + ch <= 0 || y >= footer_top {
                    y += ch + s(8);
                    continue;
                }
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
                let name_rc = RECT {
                    left: ix0,
                    top: cy,
                    right: ix1 - pct_col_w,
                    bottom: cy + s(24),
                };
                draw_runs(
                    mem.0,
                    &f_title,
                    &card.name,
                    name_rc,
                    th.text_primary,
                    TextAlign::Left,
                    true,
                );
                let old_f = SelectObject(mem.0, f_pct.0);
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
                SelectObject(mem.0, old_f);
                cy += s(24);

                // Row 2: Connection badge pill (left) + Voltage mV (right)
                let (badge_txt, badge_tone) =
                    format_connection_badge(card.online, card.charging, card.connection, lang);
                let (badge_bg, badge_fg) = match badge_tone {
                    BadgeTone::Blue => (th.badge_blue_bg, th.accent_blue),
                    BadgeTone::Green => (th.badge_green_bg, th.accent_green),
                    BadgeTone::Muted => (th.badge_muted_bg, th.text_secondary),
                };
                let badge_text_w = measure_runs_width(mem.0, &f_badge, badge_txt);
                let badge_w = (badge_text_w + s(16))
                    .max(s(42))
                    .min((ix1 - ix0 - s(64)).max(s(42)));
                let badge_rc = RECT {
                    left: ix0,
                    top: cy + s(1),
                    right: ix0 + badge_w,
                    bottom: cy + s(21),
                };
                draw_round_box(mem.0, badge_rc, s(4), badge_bg, badge_bg);
                draw_runs(
                    mem.0,
                    &f_badge,
                    badge_txt,
                    badge_rc,
                    badge_fg,
                    TextAlign::Center,
                    false,
                );

                if let Some(mv) = card.voltage_mv {
                    let mv_text = format!("{mv} mV");
                    let mv_rc = RECT {
                        left: badge_rc.right + s(6),
                        top: cy,
                        right: ix1,
                        bottom: cy + s(22),
                    };
                    draw_runs(
                        mem.0,
                        &f_sub,
                        &mv_text,
                        mv_rc,
                        th.text_secondary,
                        TextAlign::Right,
                        false,
                    );
                }
                cy += s(22) + s(8);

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
                cy += s(11);

                if !card.online {
                    let slp_rc = RECT {
                        left: ix0,
                        top: cy,
                        right: ix1,
                        bottom: cy + s(20),
                    };
                    draw_runs(
                        mem.0,
                        &f_sub,
                        tr.flyout_sleeping,
                        slp_rc,
                        th.text_secondary,
                        TextAlign::Left,
                        true,
                    );
                } else {
                    let items = card
                        .driver
                        .as_ref()
                        .map(|d| build_param_items(d, lang))
                        .unwrap_or_default();
                    if items.is_empty() {
                        let no_rc = RECT {
                            left: ix0,
                            top: cy,
                            right: ix1,
                            bottom: cy + s(20),
                        };
                        let msg = if card.loading_driver {
                            tr.flyout_loading_driver
                        } else if let Some(notice) = card.caps.readonly_notice {
                            readonly_notice_text(notice, lang)
                        } else {
                            tr.flyout_battery_only
                        };
                        draw_runs(
                            mem.0,
                            &f_sub,
                            msg,
                            no_rc,
                            th.text_secondary,
                            TextAlign::Left,
                            true,
                        );
                    } else {
                        let rows = layout_param_rows(items);
                        let col_gap = s(10);
                        let col_w = ((ix1 - ix0) - col_gap) / 2;
                        let key_h = s(PARAM_KEY_H);
                        let val_top_off = s(PARAM_KEY_H + PARAM_KEY_VAL_GAP);
                        let val_bot_off = s(PARAM_KEY_H + PARAM_KEY_VAL_GAP + PARAM_VAL_H);
                        let row_stride = s(PARAM_ROW_STRIDE);

                        let paint_cell =
                            |kind: ParamKind,
                             key_txt: &str,
                             val_txt: &str,
                             x0: i32,
                             x1: i32,
                             row_y: i32,
                             hit_boxes: &mut Vec<HitBox>| {
                                let editable = is_param_editable(card, kind);
                                let action = HitAction::ToggleSection(card_idx, kind);
                                let is_open = state.expanded
                                    == Some(ExpandedSection { card_idx, kind })
                                    && editable;
                                let is_hov = editable && state.hovered_action == Some(action);

                                let hit_rc = RECT {
                                    left: x0 - s(4),
                                    top: row_y - s(1),
                                    right: x1 + s(4),
                                    bottom: row_y + val_bot_off + s(2),
                                };
                                if editable {
                                    if is_open {
                                        draw_round_box(
                                            mem.0,
                                            hit_rc,
                                            s(6),
                                            th.cell_active_bg,
                                            th.cell_active_bg,
                                        );
                                    } else if is_hov {
                                        draw_round_box(
                                            mem.0,
                                            hit_rc,
                                            s(6),
                                            th.cell_hover_bg,
                                            th.cell_hover_bg,
                                        );
                                    }
                                    hit_boxes.push(HitBox {
                                        rect: hit_rc,
                                        action,
                                    });
                                }

                                let kr = RECT {
                                    left: x0,
                                    top: row_y,
                                    right: x1,
                                    bottom: row_y + key_h,
                                };
                                draw_runs(
                                    mem.0,
                                    &f_key,
                                    key_txt,
                                    kr,
                                    if is_open {
                                        th.accent_blue
                                    } else {
                                        th.text_secondary
                                    },
                                    TextAlign::Left,
                                    false,
                                );
                                let vr = RECT {
                                    left: x0,
                                    top: row_y + val_top_off,
                                    right: x1,
                                    bottom: row_y + val_bot_off,
                                };
                                draw_runs(
                                    mem.0,
                                    &f_val,
                                    val_txt,
                                    vr,
                                    if is_open {
                                        th.accent_blue
                                    } else {
                                        th.text_primary
                                    },
                                    TextAlign::Left,
                                    true,
                                );
                            };

                        for row in rows {
                            let left_x1 = if row.full_width { ix1 } else { ix0 + col_w };
                            paint_cell(
                                row.left.0,
                                row.left.1,
                                &row.left.2,
                                ix0,
                                left_x1,
                                cy,
                                &mut state.hit_boxes,
                            );

                            let mut expanded_in_row: Option<ParamKind> = None;
                            if state.expanded
                                == Some(ExpandedSection {
                                    card_idx,
                                    kind: row.left.0,
                                })
                                && is_param_editable(card, row.left.0)
                            {
                                expanded_in_row = Some(row.left.0);
                            }

                            if let Some((rkind, rk, rv)) = row.right {
                                let rx0 = ix0 + col_w + col_gap;
                                paint_cell(rkind, rk, &rv, rx0, ix1, cy, &mut state.hit_boxes);
                                if state.expanded
                                    == Some(ExpandedSection {
                                        card_idx,
                                        kind: rkind,
                                    })
                                    && is_param_editable(card, rkind)
                                {
                                    expanded_in_row = Some(rkind);
                                }
                            }
                            cy += row_stride;

                            if let Some(ex_kind) = expanded_in_row {
                                let pressed_action = state
                                    .dpi_hold
                                    .map(|h| HitAction::DpiStep(h.card_idx, h.delta));
                                let (dh, edit_rc) = draw_expanded_drawer(
                                    mem.0,
                                    &f_pill,
                                    &f_key,
                                    card,
                                    card_idx,
                                    ex_kind,
                                    ix0,
                                    ix1,
                                    cy,
                                    state.hovered_action,
                                    pressed_action,
                                    state.dpi_edit_focused,
                                    &th,
                                    dpi,
                                    lang,
                                    &mut state.hit_boxes,
                                );
                                if edit_rc.is_some() {
                                    latest_edit_rect = edit_rc;
                                }
                                cy += dh;
                            }
                        }
                        if !card.caps.writable
                            && let Some(notice) = card.caps.readonly_notice
                        {
                            let note_rc = RECT {
                                left: ix0,
                                top: cy + s(2),
                                right: ix1,
                                bottom: cy + s(20),
                            };
                            draw_runs(
                                mem.0,
                                &f_sub,
                                readonly_notice_text(notice, lang),
                                note_rc,
                                th.text_secondary,
                                TextAlign::Left,
                                true,
                            );
                        }
                    }
                }

                y += ch + s(8);
            }
        }

        // Clip hit boxes strictly to the visible scroll viewport so scrolled-under items
        // never intercept clicks over the fixed footer or top edge.
        state.hit_boxes.retain_mut(|hb| {
            hb.rect.top = hb.rect.top.max(0);
            hb.rect.bottom = hb.rect.bottom.min(footer_top);
            hb.rect.bottom > hb.rect.top
        });
        state.dpi_edit_rect = latest_edit_rect.filter(|rc| rc.top >= 0 && rc.bottom <= footer_top);

        // Restore full-window clip before drawing subtle scrollbar indicator & fixed footer.
        let _ = SelectClipRgn(mem.0, None);

        if state.max_scroll > 0 && footer_top > s(24) {
            let track_top = s(8);
            let track_bot = (footer_top - s(8)).max(track_top + s(12));
            let track_h = track_bot - track_top;
            let content_h = footer_top + state.max_scroll;
            let thumb_h = ((track_h as i64 * footer_top as i64) / content_h.max(1) as i64)
                .clamp(s(22) as i64, track_h as i64) as i32;
            let thumb_travel = (track_h - thumb_h).max(0);
            let thumb_y = track_top
                + ((thumb_travel as i64 * state.scroll_y as i64) / state.max_scroll.max(1) as i64)
                    as i32;
            let thumb_w = s(3).max(2);
            let thumb_rc = RECT {
                left: w - s(5).max(thumb_w + 1),
                top: thumb_y,
                right: w - s(2).max(1),
                bottom: thumb_y + thumb_h,
            };
            draw_round_box(
                mem.0,
                thumb_rc,
                thumb_w / 2 + 1,
                th.edit_bottom_rest,
                th.edit_bottom_rest,
            );
        }

        // Bottom status footer bar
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

        let btn_h = s(FOOTER_BTN_H);
        let btn_top = footer_top + (footer_h - btn_h) / 2;
        let btn_gap = s(6);

        if state.view == FlyoutView::Settings {
            // Compact hint-only footer (no duplicate Back button — top-left Back pill handles return).
            state.refresh_btn_rect = RECT::default();
            state.lang_btn_rect = RECT::default();
            state.settings_btn_rect = RECT::default();

            let hint_rc = RECT {
                left: pad_x + s(14),
                top: footer_top + 1,
                right: w - pad_x - s(14),
                bottom: h,
            };
            draw_runs(
                mem.0,
                &f_sub,
                tr.flyout_settings_autosave,
                hint_rc,
                th.text_secondary,
                TextAlign::Left,
                true,
            );
        } else {
            let refresh_txt_w = measure_runs_width(mem.0, &f_badge, tr.flyout_refresh_btn);
            let refresh_btn_w = (refresh_txt_w + s(20)).max(s(54));
            let btn_rc = RECT {
                left: w - pad_x - refresh_btn_w,
                top: btn_top,
                right: w - pad_x,
                bottom: btn_top + btn_h,
            };
            state.refresh_btn_rect = btn_rc;

            let lang_label = tr.flyout_lang_switch_btn;
            let lang_txt_w = measure_runs_width(mem.0, &f_badge, lang_label);
            let lang_btn_w = (lang_txt_w + s(20)).max(s(62));
            let lang_rc = RECT {
                left: btn_rc.left - btn_gap - lang_btn_w,
                top: btn_top,
                right: btn_rc.left - btn_gap,
                bottom: btn_top + btn_h,
            };
            state.lang_btn_rect = lang_rc;

            let gear_btn_w = s(28);
            let settings_rc = RECT {
                left: lang_rc.left - btn_gap - gear_btn_w,
                top: btn_top,
                right: lang_rc.left - btn_gap,
                bottom: btn_top + btn_h,
            };
            state.settings_btn_rect = settings_rc;

            let (footer_status, footer_color) = match state.feedback.as_ref() {
                Some(fb) => (
                    fb.text.clone(),
                    match fb.tone {
                        FeedbackTone::Info => th.accent_blue,
                        FeedbackTone::Success => th.accent_green,
                        FeedbackTone::Error => th.accent_red,
                    },
                ),
                None => (
                    i18n::format_last_updated(&state.updated_hhmm, lang),
                    th.text_secondary,
                ),
            };
            let time_rc = RECT {
                left: pad_x,
                top: footer_top + 1,
                right: settings_rc.left - s(8),
                bottom: h,
            };
            draw_runs(
                mem.0,
                &f_sub,
                &footer_status,
                time_rc,
                footer_color,
                TextAlign::Left,
                true,
            );

            // 4x supersampled Win11 Segoe Fluent Icons Settings gear button
            let gear_fill = if state.settings_hovered {
                th.btn_hover_bg
            } else {
                th.btn_bg
            };
            draw_round_box(mem.0, settings_rc, s(4), gear_fill, th.btn_border);
            draw_gear_icon(mem.0, settings_rc, th.text_primary, dpi);

            // Target-language switch pill button (`English` in ZH mode, `简体中文` in EN mode)
            let lang_fill = if state.lang_hovered {
                th.btn_hover_bg
            } else {
                th.btn_bg
            };
            draw_round_box(mem.0, lang_rc, s(4), lang_fill, th.btn_border);
            draw_runs(
                mem.0,
                &f_badge,
                lang_label,
                lang_rc,
                th.text_primary,
                TextAlign::Center,
                false,
            );

            let btn_fill = if state.refresh_hovered {
                th.btn_hover_bg
            } else {
                th.btn_bg
            };
            draw_round_box(mem.0, btn_rc, s(4), btn_fill, th.btn_border);
            draw_runs(
                mem.0,
                &f_badge,
                tr.flyout_refresh_btn,
                btn_rc,
                th.text_primary,
                TextAlign::Center,
                false,
            );
        }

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
    lang: Lang,
    initial_view: FlyoutView,
    prefs: FlyoutPrefs,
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
        lang,
        view: initial_view,
        prefs,
        pending_prefs: Vec::new(),
        cards,
        updated_hhmm,
        refresh_btn_rect: RECT::default(),
        refresh_hovered: false,
        lang_btn_rect: RECT::default(),
        lang_hovered: false,
        settings_btn_rect: RECT::default(),
        settings_hovered: false,
        expanded: None,
        hit_boxes: Vec::new(),
        hovered_action: None,
        dpi_edit: None,
        dpi_edit_rect: None,
        dpi_edit_focused: false,
        dpi_hold: None,
        dpi_pending_commit: None,
        collapse_after_write: false,
        writing: false,
        pending_write: None,
        feedback: None,
        suppress_deactivate: false,
        deactivate_guard_until_ms: 0,
        mouse_tracked: false,
        scroll_y: 0,
        max_scroll: 0,
        viewport_h: 0,
    });
    let state_ptr = Box::into_raw(state);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            FLYOUT_CLASS_NAME,
            w!("BatteryHub"),
            WS_POPUP | WS_CLIPCHILDREN,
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

        let work = work_area_for_anchor(st.anchor);
        let metrics = compute_flyout_metrics_for_view(
            st.view,
            &st.cards,
            st.expanded,
            st.prefs,
            work,
            st.dpi,
            st.lang,
        );
        st.scroll_y = 0;
        st.max_scroll = metrics.max_scroll;
        st.viewport_h = metrics.viewport_height;
        sync_state_hit_boxes(st, metrics.width);
        let (fx, fy) =
            compute_flyout_position(st.anchor, work, metrics.width, metrics.height, st.dpi);

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            fx,
            fy,
            metrics.width,
            metrics.height,
            SWP_NOACTIVATE,
        );
        // Re-check monitor DPI after positioning onto the target monitor (multi-monitor mixed DPI).
        let moved_dpi = GetDpiForWindow(hwnd);
        if moved_dpi > 0 && moved_dpi != st.dpi {
            st.dpi = moved_dpi;
            let m2 = compute_flyout_metrics_for_view(
                st.view,
                &st.cards,
                st.expanded,
                st.prefs,
                work,
                st.dpi,
                st.lang,
            );
            st.max_scroll = m2.max_scroll;
            st.viewport_h = m2.viewport_height;
            sync_state_hit_boxes(st, m2.width);
            let (fx2, fy2) = compute_flyout_position(st.anchor, work, m2.width, m2.height, st.dpi);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                fx2,
                fy2,
                m2.width,
                m2.height,
                SWP_NOACTIVATE,
            );
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    Some(hwnd)
}

/// Updates an already-open flyout in place (used when clicking the footer Refresh button).
pub fn update_flyout(hwnd: HWND, cards: Vec<FlyoutCard>, updated_hhmm: String, lang: Lang) {
    update_flyout_inner(hwnd, cards, updated_hhmm, lang, false);
}

/// Updates an already-open flyout in place from an asynchronous wake-check probe while preserving
/// any user-opened accordion (remapped by `device_key`) and any in-flight hardware write state.
pub fn update_flyout_live(hwnd: HWND, cards: Vec<FlyoutCard>, updated_hhmm: String, lang: Lang) {
    update_flyout_inner(hwnd, cards, updated_hhmm, lang, true);
}

fn update_flyout_inner(
    hwnd: HWND,
    cards: Vec<FlyoutCard>,
    updated_hhmm: String,
    lang: Lang,
    preserve_interaction: bool,
) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        let remapped = remap_expanded_after_cards_update(&st.cards, &cards, st.expanded);
        st.cards = cards;
        st.expanded = remapped;
        st.updated_hhmm = updated_hhmm;
        st.lang = lang;
        st.light = is_apps_light_theme();
        let reset_edit = if preserve_interaction {
            st.dpi_pending_commit.is_none() && !st.dpi_edit_focused
        } else {
            cancel_dpi_hold(hwnd, st);
            cancel_dpi_debounce(hwnd, st);
            st.collapse_after_write = false;
            st.writing = false;
            st.feedback = None;
            true
        };
        relayout_flyout(hwnd, st, reset_edit, false, false);
    }
}

/// Switches the active language of an already-open flyout immediately in place (zero HID I/O).
pub fn update_flyout_language(hwnd: HWND, lang: Lang) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        st.lang = lang;
        st.prefs.language = lang;
        if st.writing {
            st.feedback = Some(WriteFeedback {
                text: i18n::strings(lang).flyout_writing.to_string(),
                tone: FeedbackTone::Info,
            });
        } else {
            st.feedback = None;
        }
        relayout_flyout(hwnd, st, false, false, false);
    }
}

/// Drains all queued preference changes posted from the flyout's built-in Settings view.
pub fn take_pending_prefs(hwnd: HWND) -> Vec<PrefAction> {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Vec::new();
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return Vec::new();
    }
    unsafe { std::mem::take(&mut (*ptr).pending_prefs) }
}

/// Synchronizes authoritative app preferences into an already-open flyout without closing it.
pub fn update_flyout_prefs(hwnd: HWND, prefs: FlyoutPrefs) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        st.prefs = prefs;
        st.lang = prefs.language;
        relayout_flyout(hwnd, st, false, false, false);
    }
}

/// Switches an already-open flyout in place to `view` (`Devices` or `Settings`).
pub fn switch_flyout_view(hwnd: HWND, view: FlyoutView) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        switch_state_view(hwnd, &mut *ptr, view);
    }
}

/// Guards an open flyout against transient cross-process `WM_ACTIVATE(WA_INACTIVE)` blips
/// triggered by `SetParent(widget, Shell_TrayWnd)` / `Shell_NotifyIconW` during live display-mode
/// switching in the built-in Settings view.
pub fn set_flyout_mode_switch_guard(hwnd: HWND, active: bool) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        st.suppress_deactivate = active;
        st.deactivate_guard_until_ms = GetTickCount64().saturating_add(350);
    }
}

/// Smoothly updates the open flyout's anchor rectangle (e.g. after switching between tray icon and
/// taskbar widget) and keeps foreground focus firmly on the flyout without triggering auto-close.
pub fn reanchor_and_focus_flyout(hwnd: HWND, new_anchor: RECT) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        let prev_suppress = st.suppress_deactivate;
        st.suppress_deactivate = true;
        st.anchor = new_anchor;
        relayout_flyout(hwnd, st, false, false, false);
        let _ = SetForegroundWindow(hwnd);
        st.suppress_deactivate = prev_suppress;
    }
}

/// Returns `true` when the current foreground window is null, our own app, or the Windows taskbar
/// (`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`) — indicating a spurious mode-switch focus blip
/// rather than the user intentionally clicking another application.
fn is_taskbar_or_own_foreground(flyout_hwnd: HWND, owner_hwnd: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || fg == flyout_hwnd || fg == owner_hwnd {
        return true;
    }
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(fg, &mut buf) };
    if len <= 0 {
        return false;
    }
    let cls = String::from_utf16_lossy(&buf[..len as usize]);
    cls == "Shell_TrayWnd" || cls == "Shell_SecondaryTrayWnd"
}

/// Retrieves the queued hardware write request posted by the flyout (leak-free handoff to `TrayApp`).
pub fn take_pending_write(hwnd: HWND) -> Option<PendingWrite> {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return None;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return None;
    }
    unsafe { (*ptr).pending_write.take() }
}

/// Applies the hardware readback result of a write to the open flyout card without touching
/// battery smoothing state, keeping the current accordion open and syncing any DPI `EDIT` box.
pub fn apply_card_write_result(
    hwnd: HWND,
    device_key: &str,
    result: Result<(DriverInfo, WriteCaps), WriteErrKind>,
) {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FlyoutState };
    if ptr.is_null() {
        return;
    }
    unsafe {
        let st = &mut *ptr;
        st.writing = false;
        let tr = i18n::strings(st.lang);
        let reset_edit_text = match result {
            Ok((info, caps)) => {
                if let Some(card) = st.cards.iter_mut().find(|c| c.device_key == device_key) {
                    card.driver = Some(info);
                    card.caps = caps;
                }
                st.feedback = Some(WriteFeedback {
                    text: tr.flyout_write_ok.to_string(),
                    tone: FeedbackTone::Success,
                });
                if st.collapse_after_write {
                    st.collapse_after_write = false;
                    cancel_dpi_hold(hwnd, st);
                    cancel_dpi_debounce(hwnd, st);
                    st.expanded = None;
                    st.hovered_action = None;
                }
                st.dpi_pending_commit.is_none()
            }
            Err(WriteErrKind::Offline) => {
                st.collapse_after_write = false;
                st.feedback = Some(WriteFeedback {
                    text: tr.flyout_write_offline.to_string(),
                    tone: FeedbackTone::Error,
                });
                true
            }
            Err(WriteErrKind::Failed(stage)) => {
                st.collapse_after_write = false;
                st.feedback = Some(WriteFeedback {
                    text: format!("{} ({stage})", tr.flyout_write_fail),
                    tone: FeedbackTone::Error,
                });
                true
            }
        };
        let _ = SetTimer(Some(hwnd), TIMER_FEEDBACK_ID, FEEDBACK_CLEAR_MS, None);
        relayout_flyout(hwnd, st, reset_edit_text, false, false);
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
        WM_CTLCOLOREDIT => {
            let th = flyout_theme(st.light);
            let edit_hdc = HDC(wparam.0 as *mut c_void);
            unsafe {
                SetTextColor(edit_hdc, th.text_primary);
                SetBkColor(edit_hdc, th.edit_bg);
            }
            if let Some(host) = st.dpi_edit.as_ref() {
                return LRESULT(host.bg_brush.0.0 as isize);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE && !st.suppress_deactivate {
                let activating = HWND(lparam.0 as *mut c_void);
                let is_own_child = !activating.0.is_null()
                    && (activating == hwnd || unsafe { IsChild(hwnd, activating).as_bool() });
                if !is_own_child {
                    let guarded_blip = unsafe { GetTickCount64() } < st.deactivate_guard_until_ms
                        && is_taskbar_or_own_foreground(hwnd, st.owner_hwnd);
                    if guarded_blip {
                        st.suppress_deactivate = true;
                        unsafe {
                            let _ = SetForegroundWindow(hwnd);
                        }
                        st.suppress_deactivate = false;
                    } else {
                        unsafe {
                            let _ = DestroyWindow(hwnd);
                        }
                    }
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
        WM_FLYOUT_SUBMIT_DPI => {
            if let Some(ExpandedSection {
                card_idx,
                kind: ParamKind::Dpi,
            }) = st.expanded
            {
                submit_dpi_from_edit(hwnd, st, card_idx);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_FEEDBACK_ID => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_FEEDBACK_ID);
                    }
                    if st.feedback.take().is_some() {
                        unsafe {
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
                TIMER_DPI_REPEAT_ID => {
                    if let Some(mut hold) = st.dpi_hold {
                        if !hold.repeating {
                            hold.repeating = true;
                            st.dpi_hold = Some(hold);
                            unsafe {
                                let _ = SetTimer(
                                    Some(hwnd),
                                    TIMER_DPI_REPEAT_ID,
                                    DPI_REPEAT_INTERVAL_MS,
                                    None,
                                );
                            }
                        }
                        let mut pt = POINT::default();
                        let still_over = unsafe {
                            GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool()
                        } && {
                            let pad = scale_px(6, st.dpi);
                            let tol = RECT {
                                left: hold.rect.left - pad,
                                top: hold.rect.top - pad,
                                right: hold.rect.right + pad,
                                bottom: hold.rect.bottom + pad,
                            };
                            pt_in_rect(tol, pt.x, pt.y)
                        };
                        if still_over {
                            apply_dpi_step_preview(st, hold.card_idx, hold.delta);
                        }
                    } else {
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_DPI_REPEAT_ID);
                        }
                    }
                }
                TIMER_DPI_DEBOUNCE_ID => {
                    flush_dpi_pending_commit(hwnd, st);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DPI_REPEAT_ID);
            }
            if st.dpi_hold.take().is_some() {
                schedule_dpi_debounce(hwnd, st);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let over_refresh = pt_in_rect(st.refresh_btn_rect, x, y);
            let over_lang = pt_in_rect(st.lang_btn_rect, x, y);
            let over_settings = pt_in_rect(st.settings_btn_rect, x, y);
            let over_hit = hit_test_boxes(&st.hit_boxes, x, y).map(|hb| hb.action);

            let mut dirty = false;
            if over_refresh != st.refresh_hovered {
                st.refresh_hovered = over_refresh;
                dirty = true;
            }
            if over_lang != st.lang_hovered {
                st.lang_hovered = over_lang;
                dirty = true;
            }
            if over_settings != st.settings_hovered {
                st.settings_hovered = over_settings;
                dirty = true;
            }
            if over_hit != st.hovered_action {
                st.hovered_action = over_hit;
                dirty = true;
            }
            if dirty {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            if !st.mouse_tracked {
                st.mouse_tracked = true;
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
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            st.mouse_tracked = false;
            let mut dirty = false;
            if st.refresh_hovered {
                st.refresh_hovered = false;
                dirty = true;
            }
            if st.lang_hovered {
                st.lang_hovered = false;
                dirty = true;
            }
            if st.settings_hovered {
                st.settings_hovered = false;
                dirty = true;
            }
            if st.hovered_action.take().is_some() {
                dirty = true;
            }
            if dirty {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            handle_mouse_wheel(hwnd, st, wparam);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_child = HWND(wparam.0 as *mut c_void) != hwnd;
            if !hit_child
                && (st.refresh_hovered
                    || st.lang_hovered
                    || st.settings_hovered
                    || st.hovered_action.is_some())
            {
                unsafe {
                    if let Ok(hand) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(Some(hand));
                        return LRESULT(1);
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(hit) = hit_test_boxes(&st.hit_boxes, x, y)
                && let HitAction::DpiStep(card_idx, delta) = hit.action
            {
                if !st.writing {
                    let hit_rect = hit.rect;
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_DPI_DEBOUNCE_ID);
                    }
                    apply_dpi_step_preview(st, card_idx, delta);
                    st.dpi_hold = Some(DpiHoldState {
                        card_idx,
                        delta,
                        rect: hit_rect,
                        repeating: false,
                    });
                    unsafe {
                        SetCapture(hwnd);
                        let _ =
                            SetTimer(Some(hwnd), TIMER_DPI_REPEAT_ID, DPI_REPEAT_INITIAL_MS, None);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.dpi_hold.is_some() {
                cancel_dpi_hold(hwnd, st);
                schedule_dpi_debounce(hwnd, st);
                return LRESULT(0);
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if pt_in_rect(st.refresh_btn_rect, x, y) {
                if !st.writing && !st.owner_hwnd.0.is_null() {
                    cancel_dpi_debounce(hwnd, st);
                    unsafe {
                        let _ = PostMessageW(
                            Some(st.owner_hwnd),
                            WM_FLYOUT_REFRESH,
                            WPARAM(hwnd.0 as usize),
                            LPARAM(0),
                        );
                    }
                }
            } else if pt_in_rect(st.lang_btn_rect, x, y) {
                if !st.owner_hwnd.0.is_null() {
                    unsafe {
                        let _ = PostMessageW(
                            Some(st.owner_hwnd),
                            WM_FLYOUT_TOGGLE_LANG,
                            WPARAM(hwnd.0 as usize),
                            LPARAM(0),
                        );
                    }
                }
            } else if pt_in_rect(st.settings_btn_rect, x, y) {
                let next_view = match st.view {
                    FlyoutView::Devices => FlyoutView::Settings,
                    FlyoutView::Settings => FlyoutView::Devices,
                };
                switch_state_view(hwnd, st, next_view);
            } else if let Some(hit) = hit_test_boxes(&st.hit_boxes, x, y) {
                let action = hit.action;
                match action {
                    HitAction::ToggleSection(card_idx, kind) => {
                        cancel_dpi_hold(hwnd, st);
                        cancel_dpi_debounce(hwnd, st);
                        st.collapse_after_write = false;
                        let target = ExpandedSection { card_idx, kind };
                        let opening = st.expanded != Some(target);
                        if opening {
                            st.expanded = Some(target);
                        } else {
                            st.expanded = None;
                        }
                        st.hovered_action = None;
                        relayout_flyout(hwnd, st, true, opening && kind == ParamKind::Dpi, opening);
                    }
                    HitAction::Write(card_idx, param) => {
                        cancel_dpi_hold(hwnd, st);
                        cancel_dpi_debounce(hwnd, st);
                        st.collapse_after_write = false;
                        // Avoid wearing mouse flash when re-clicking the already active 20K toggle pill.
                        let already_active = st
                            .cards
                            .get(card_idx)
                            .and_then(|c| c.driver.as_ref())
                            .is_some_and(|info| matches!(param, WriteParam::Turbo20k(en) if info.turbo_20k == Some(en)));
                        if !already_active {
                            queue_write_param(hwnd, st, card_idx, param);
                        }
                    }
                    HitAction::DpiStep(_, _) => {
                        // Handled on `WM_LBUTTONDOWN` (with hold-to-repeat + debounced write).
                    }
                    HitAction::DpiSubmit(card_idx) => {
                        submit_dpi_from_edit(hwnd, st, card_idx);
                    }
                    HitAction::SwitchView(target) => {
                        switch_state_view(hwnd, st, target);
                    }
                    HitAction::Pref(pref_act) => {
                        apply_pref_click(hwnd, st, pref_act);
                    }
                }
            } else if st.dpi_edit_rect.is_some_and(|rc| pt_in_rect(rc, x, y))
                && let Some(host) = st.dpi_edit.as_ref()
            {
                // Clicking padding inside the Fluent TextBox frame focuses the child `EDIT`.
                st.suppress_deactivate = true;
                unsafe {
                    let _ = SetFocus(Some(host.hwnd));
                }
                st.suppress_deactivate = false;
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            cancel_dpi_hold(hwnd, st);
            cancel_dpi_debounce(hwnd, st);
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_FEEDBACK_ID);
            }
            destroy_dpi_edit(st);
            if !st.owner_hwnd.0.is_null() {
                unsafe {
                    let _ = PostMessageW(
                        Some(st.owner_hwnd),
                        WM_FLYOUT_CLOSED,
                        WPARAM(hwnd.0 as usize),
                        LPARAM(0),
                    );
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            destroy_dpi_edit(st);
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
            format_connection_badge(true, false, ConnectionMode::Wireless, Lang::Zh),
            ("2.4G", BadgeTone::Blue)
        );
        assert_eq!(
            format_connection_badge(true, true, ConnectionMode::Wired, Lang::Zh),
            ("有线充电", BadgeTone::Green)
        );
        assert_eq!(
            format_connection_badge(false, false, ConnectionMode::Wireless, Lang::Zh),
            ("休眠缓存", BadgeTone::Muted)
        );
        assert_eq!(
            format_connection_badge(true, true, ConnectionMode::Wired, Lang::En),
            ("Charging", BadgeTone::Green)
        );
        assert_eq!(
            format_connection_badge(true, false, ConnectionMode::Wired, Lang::En),
            ("Wired", BadgeTone::Blue)
        );
        assert_eq!(
            format_connection_badge(false, false, ConnectionMode::Wireless, Lang::En),
            ("Sleep Cache", BadgeTone::Muted)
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
            ..Default::default()
        };

        let pairs_zh = build_param_pairs(&info, Lang::Zh);
        assert!(
            pairs_zh
                .iter()
                .any(|(k, v)| *k == "DPI" && v == "1600 (第 2/4 档)")
        );
        assert!(
            pairs_zh
                .iter()
                .any(|(k, v)| *k == "回报率" && v == "2000 Hz")
        );
        assert!(pairs_zh.iter().any(|(k, v)| *k == "LOD" && v == "0.7 mm"));
        assert!(pairs_zh.iter().any(|(k, v)| *k == "休眠" && v == "5 分钟"));
        assert!(pairs_zh.iter().any(|(k, v)| *k == "去抖" && v == "2 ms"));
        assert!(
            pairs_zh
                .iter()
                .any(|(k, v)| *k == "传感器" && v == "MS开 · 直线关 · 波纹关")
        );
        assert!(
            pairs_zh
                .iter()
                .any(|(k, v)| *k == "固件" && v == "v5.09 / v5.08")
        );

        let pairs_en = build_param_pairs(&info, Lang::En);
        assert!(
            pairs_en
                .iter()
                .any(|(k, v)| *k == "DPI" && v == "1600 (Stage 2/4)")
        );
        assert!(
            pairs_en
                .iter()
                .any(|(k, v)| *k == "Polling Rate" && v == "2000 Hz")
        );
        assert!(pairs_en.iter().any(|(k, v)| *k == "LOD" && v == "0.7 mm"));
        assert!(
            pairs_en
                .iter()
                .any(|(k, v)| *k == "Auto Sleep" && v == "5 min")
        );
        assert!(
            pairs_en
                .iter()
                .any(|(k, v)| *k == "Debounce" && v == "2 ms")
        );
        assert!(
            pairs_en
                .iter()
                .any(|(k, v)| *k == "Sensor" && v == "MS On · Angle Off · Ripple Off")
        );
        assert!(
            pairs_en
                .iter()
                .any(|(k, v)| *k == "Firmware" && v == "v5.09 / v5.08")
        );

        // Both languages keep the exact same 2-column row structure (Sensor on full-width row)
        let rows_zh = layout_param_rows(build_param_items(&info, Lang::Zh));
        let rows_en = layout_param_rows(build_param_items(&info, Lang::En));
        assert_eq!(rows_zh.len(), rows_en.len());
        assert!(rows_en.last().is_some_and(|r| r.full_width
            && r.left.0 == ParamKind::Sensor
            && r.left.1 == "Sensor"));

        // Unsupported fields are gracefully omitted
        let minimal = DriverInfo {
            polling_rate_hz: Some(1000),
            ..Default::default()
        };
        assert_eq!(
            build_param_pairs(&minimal, Lang::Zh),
            vec![("回报率", "1000 Hz".to_string())]
        );
        assert_eq!(
            build_param_pairs(&minimal, Lang::En),
            vec![("Polling Rate", "1000 Hz".to_string())]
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
        let title = "Pulsar TenZ 2.0 Mini Misty Blue";
        for &dpi in &[96u32, 144u32] {
            let s = |v: i32| scale_px(v, dpi);
            let avail_w = s(FLYOUT_LOGICAL_WIDTH) - s(12) * 2 - s(14) * 2 - s(56);
            unsafe {
                let dc = OwnedDc(CreateCompatibleDC(None));
                let f_title = FontPair::new(
                    dc.0,
                    s(TITLE_CJK_PX),
                    s(TITLE_LATIN_PX),
                    FW_SEMIBOLD.0 as i32,
                );
                let title_w = measure_runs_width(dc.0, &f_title, title);
                assert!(
                    title_w <= avail_w,
                    "title width {}px exceeds available {}px at {} DPI",
                    title_w,
                    avail_w,
                    dpi
                );
            }
        }
    }

    #[test]
    fn splits_mixed_cjk_and_latin_runs_precisely() {
        assert_eq!(
            split_script_runs("800 (第 2/6 档)"),
            vec![
                (false, "800 ("),
                (true, "第"),
                (false, " 2/6 "),
                (true, "档"),
                (false, ")"),
            ]
        );
        assert_eq!(
            split_script_runs("30 秒"),
            vec![(false, "30 "), (true, "秒")]
        );
        assert_eq!(
            split_script_runs("上次刷新 00:24"),
            vec![(true, "上次刷新"), (false, " 00:24")]
        );
        assert_eq!(
            split_script_runs("MS关 · 直线关 · 波纹关"),
            vec![
                (false, "MS"),
                (true, "关"),
                (false, " · "),
                (true, "直线关"),
                (false, " · "),
                (true, "波纹关"),
            ]
        );
        assert_eq!(split_script_runs("2000 Hz"), vec![(false, "2000 Hz")]);
    }

    #[test]
    fn bilingual_ui_strings_fit_within_flyout_bounds_at_96_and_144_dpi() {
        for &dpi in &[96u32, 144u32] {
            let s = |v: i32| scale_px(v, dpi);
            let card_inner_w = s(FLYOUT_LOGICAL_WIDTH) - s(12) * 2 - s(14) * 2;
            let col_w = (card_inner_w - s(10)) / 2;
            let footer_inner_w = s(FLYOUT_LOGICAL_WIDTH) - s(12) * 2;

            unsafe {
                let dc = OwnedDc(CreateCompatibleDC(None));
                let f_sub =
                    FontPair::new(dc.0, s(SUB_CJK_PX), s(SUB_LATIN_PX), FW_REGULAR.0 as i32);
                let f_badge =
                    FontPair::new(dc.0, s(BADGE_CJK_PX), s(BADGE_LATIN_PX), FW_MEDIUM.0 as i32);
                let f_key =
                    FontPair::new(dc.0, s(KEY_CJK_PX), s(KEY_LATIN_PX), FW_REGULAR.0 as i32);
                let f_val = FontPair::new(dc.0, s(VAL_CJK_PX), s(VAL_LATIN_PX), FW_MEDIUM.0 as i32);

                // Baseline alignment & vertical bounds check: both CJK & Latin metrics stay valid
                // and share the exact same typographic baseline inside their layout boxes.
                let key_rc = RECT {
                    left: 0,
                    top: 0,
                    right: col_w,
                    bottom: s(PARAM_KEY_H),
                };
                let key_base = f_key.baseline_y(key_rc);
                assert_eq!(
                    (key_base - f_key.latin_tm.tmAscent) + f_key.latin_tm.tmAscent,
                    (key_base - f_key.cjk_tm.tmAscent) + f_key.cjk_tm.tmAscent
                );
                assert!(
                    f_key.latin_tm.tmHeight <= s(PARAM_KEY_H) + s(2)
                        && f_key.cjk_tm.tmHeight <= s(PARAM_KEY_H) + s(2),
                    "key font height exceeds box at {dpi} DPI (latin={}, cjk={}, box={})",
                    f_key.latin_tm.tmHeight,
                    f_key.cjk_tm.tmHeight,
                    s(PARAM_KEY_H)
                );
                assert!(
                    f_val.latin_tm.tmHeight <= s(PARAM_VAL_H) + s(2)
                        && f_val.cjk_tm.tmHeight <= s(PARAM_VAL_H) + s(2),
                    "val font height exceeds box at {dpi} DPI (latin={}, cjk={}, box={})",
                    f_val.latin_tm.tmHeight,
                    f_val.cjk_tm.tmHeight,
                    s(PARAM_VAL_H)
                );

                for lang in [Lang::Zh, Lang::En] {
                    let tr = i18n::strings(lang);

                    // Empty card text fits cleanly inside card width
                    assert!(
                        measure_runs_width(dc.0, &f_val, tr.flyout_empty) <= card_inner_w,
                        "empty text overflow for {lang:?} at {dpi} DPI"
                    );

                    // Param keys & values fit inside their 2-column / full-width boxes
                    for key in [
                        tr.param_dpi,
                        tr.param_polling,
                        tr.param_lod,
                        tr.param_sleep,
                        tr.param_debounce,
                        tr.param_firmware,
                    ] {
                        assert!(
                            measure_runs_width(dc.0, &f_key, key) <= col_w,
                            "param key '{key}' overflow for {lang:?} at {dpi} DPI"
                        );
                    }

                    let dpi_val = i18n::format_dpi_compact(26000, Some(4), Some(5), lang);
                    assert!(
                        measure_runs_width(dc.0, &f_val, &dpi_val) <= col_w,
                        "DPI value '{dpi_val}' overflow for {lang:?} at {dpi} DPI"
                    );

                    let sleep_val = i18n::format_sleep_compact(30, lang);
                    assert!(
                        measure_runs_width(dc.0, &f_val, &sleep_val) <= col_w,
                        "sleep value '{sleep_val}' overflow for {lang:?} at {dpi} DPI"
                    );

                    let sensor_full = format!(
                        "{} · {} · {}",
                        tr.sensor_ms_off, tr.sensor_angle_off, tr.sensor_ripple_off
                    );
                    assert!(
                        measure_runs_width(dc.0, &f_val, &sensor_full) <= card_inner_w,
                        "sensor row overflow for {lang:?} at {dpi} DPI"
                    );

                    // Connection badges leave ample space for voltage on the right
                    for badge in [
                        tr.badge_sleep,
                        tr.badge_charging,
                        tr.badge_wired,
                        tr.badge_wireless,
                    ] {
                        let badge_w =
                            (measure_runs_width(dc.0, &f_badge, badge) + s(16)).max(s(42));
                        let mv_w = measure_runs_width(dc.0, &f_sub, "4200 mV");
                        assert!(
                            badge_w + s(6) + mv_w <= card_inner_w,
                            "badge '{badge}' + voltage overflow for {lang:?} at {dpi} DPI"
                        );
                    }

                    assert!(
                        measure_runs_width(dc.0, &f_sub, tr.flyout_sleeping) <= card_inner_w,
                        "sleeping notice overflow for {lang:?} at {dpi} DPI"
                    );
                    assert!(
                        measure_runs_width(dc.0, &f_sub, tr.flyout_battery_only) <= card_inner_w,
                        "battery-only notice overflow for {lang:?} at {dpi} DPI"
                    );

                    // Footer: timestamp + gap + [⚙] + gap + [English / 简体中文] + gap + [Refresh / 刷新] must fit
                    let updated_text = i18n::format_last_updated("23:59", lang);
                    let time_w = measure_runs_width(dc.0, &f_sub, &updated_text);
                    let gear_w = s(28);
                    let refresh_w = (measure_runs_width(dc.0, &f_badge, tr.flyout_refresh_btn)
                        + s(20))
                    .max(s(54));
                    let lang_w = (measure_runs_width(dc.0, &f_badge, tr.flyout_lang_switch_btn)
                        + s(20))
                    .max(s(62));

                    let footer_needed = time_w + s(8) + gear_w + s(6) + lang_w + s(6) + refresh_w;
                    assert!(
                        footer_needed <= footer_inner_w,
                        "footer overflow ({footer_needed} > {footer_inner_w}) for {lang:?} at {dpi} DPI"
                    );

                    // Settings view footer: hint-only text fits cleanly inside card inner bounds
                    let autosave_w = measure_runs_width(dc.0, &f_sub, tr.flyout_settings_autosave);
                    assert!(
                        autosave_w <= card_inner_w,
                        "settings footer hint overflow for {lang:?} at {dpi} DPI"
                    );
                }
            }
        }
    }

    #[test]
    fn accordion_drawer_layouts_and_pills_fit_cleanly_at_96_and_144_dpi() {
        use crate::protocol::write_capabilities;
        use crate::registry::{Brand, DeviceSpec, ProtocolKind};

        let tenz_spec = DeviceSpec {
            vid: 0x3710,
            pid: 0x5504,
            default_name: "Pulsar TenZ 2.0 Mini Misty Blue",
            brand: Brand::Pulsar,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::Pulsar3955,
        };
        let tenz_info = DriverInfo {
            detected_model: Some("Pulsar TenZ 2.0 Mini Misty Blue"),
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200, 6400, 12800]),
            polling_rate_hz: Some(2000),
            lod_mm: Some(0.7),
            sleep_secs: Some(30),
            debounce_ms: Some(4),
            motion_sync: Some(false),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            active_profile: Some(1),
            mouse_firmware: Some("v5.09".into()),
            dongle_firmware: Some("v5.08".into()),
            sensor_kind: Some(SensorKind::Pulsar3955),
            max_polling_rate_hz: Some(8000),
            cid_mid: Some((87, 107)),
            ..Default::default()
        };
        let tenz_caps = write_capabilities(&tenz_spec, &tenz_info);
        let tenz_card = FlyoutCard {
            device_key: "addr_2d7ca5".into(),
            hid_path: Some(r"\\?\hid#vid_3710&pid_5504&mi_01#tenz".into()),
            device_index: 0xFF,
            vid_pid: (0x3710, 0x5504),
            name: "Pulsar TenZ 2.0 Mini Misty Blue".into(),
            percent: Some(85),
            voltage_mv: Some(4040),
            charging: false,
            online: true,
            loading_driver: false,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            driver: Some(tenz_info.clone()),
            caps: tenz_caps,
        };

        // All 6 writable controls expand; Firmware stays strictly non-editable.
        for k in [
            ParamKind::Dpi,
            ParamKind::Polling,
            ParamKind::Lod,
            ParamKind::Sleep,
            ParamKind::Debounce,
            ParamKind::Sensor,
        ] {
            assert!(is_param_editable(&tenz_card, k));
        }
        assert!(!is_param_editable(&tenz_card, ParamKind::Firmware));
        // Pulsar 3955 full 11 LOD stops occupy 2 compact rows; 6 DPI stages + adjust row = 3 rows.
        assert_eq!(tenz_card.caps.lod_tenths_mm.len(), 11);
        assert_eq!(drawer_pill_rows(&tenz_card, ParamKind::Lod), 2);
        assert_eq!(drawer_pill_rows(&tenz_card, ParamKind::Dpi), 3);

        // Read-only protocol card (Scyrox64 / Nordic54) exposes zero editable controls.
        let readonly_card = FlyoutCard {
            caps: WriteCaps::default(),
            ..tenz_card.clone()
        };
        for k in [
            ParamKind::Dpi,
            ParamKind::Polling,
            ParamKind::Lod,
            ParamKind::Sleep,
            ParamKind::Debounce,
            ParamKind::Sensor,
            ParamKind::Firmware,
        ] {
            assert!(!is_param_editable(&readonly_card, k));
        }

        // Verify pill labels, symmetric 6-control / 4-control DPI steppers, and EDIT centering at 96 & 144 DPI.
        assert_eq!(tenz_card.caps.dpi_fine_step, Some(1));
        for &dpi in &[96u32, 144u32] {
            let s = |v: i32| scale_px(v, dpi);
            let win_w = s(FLYOUT_LOGICAL_WIDTH);
            let dx0 = s(12) + s(14) + s(DRAWER_INSET_X);
            let dx1 = win_w - s(12) - s(14) - s(DRAWER_INSET_X);
            let gap_x = s(PILL_GAP_X);
            let pill_h = s(PILL_H);

            // 6-control symmetric stepper for 1-DPI sensors: `[-10] [-1] [EDIT] [+1] [+10]  [✓]`
            let r6 = dpi_adjust_row_rects(dx0, dx1, 100, pill_h, true, dpi);
            let fm = r6.fine_minus.expect("1-DPI sensor must expose -1 button");
            let fp = r6.fine_plus.expect("1-DPI sensor must expose +1 button");
            assert!(r6.coarse_minus.right < fm.left);
            assert!(fm.right < r6.edit.left);
            assert!(r6.edit.right < fp.left);
            assert!(fp.right < r6.coarse_plus.left);
            assert!(r6.coarse_plus.right < r6.apply.left);
            assert_eq!(
                r6.coarse_minus.right - r6.coarse_minus.left,
                r6.coarse_plus.right - r6.coarse_plus.left
            );
            assert_eq!(fm.right - fm.left, fp.right - fp.left);
            assert!(r6.apply.left - r6.coarse_plus.right > fm.left - r6.coarse_minus.right);
            assert!(r6.edit.right - r6.edit.left >= s(80));

            // 4-control symmetric stepper for 10/50-step sensors: `[-10/-50] [EDIT] [+10/+50]  [✓]`
            let r4 = dpi_adjust_row_rects(dx0, dx1, 100, pill_h, false, dpi);
            assert!(r4.fine_minus.is_none() && r4.fine_plus.is_none());
            assert!(r4.coarse_minus.right < r4.edit.left);
            assert!(r4.edit.right < r4.coarse_plus.left);
            assert!(r4.coarse_plus.right < r4.apply.left);
            assert_eq!(
                r4.coarse_minus.right - r4.coarse_minus.left,
                r4.coarse_plus.right - r4.coarse_plus.left
            );
            assert!(r4.apply.left - r4.coarse_plus.right > r4.edit.left - r4.coarse_minus.right);

            // DPI EDIT box locates cleanly inside the card bounds when DPI is expanded.
            let edit_rc = locate_dpi_edit_rect(
                std::slice::from_ref(&tenz_card),
                Some(ExpandedSection {
                    card_idx: 0,
                    kind: ParamKind::Dpi,
                }),
                win_w,
                0,
                dpi,
                Lang::Zh,
            )
            .expect("DPI edit rect must resolve");
            assert_eq!(edit_rc.left, r6.edit.left);
            assert_eq!(edit_rc.right, r6.edit.right);

            // Child EDIT inner rect stays vertically centered above the 2px Fluent focus bar.
            let edit_font = make_cleartype_font(
                w!("Segoe UI Variable Text"),
                s(EDIT_LATIN_PX),
                FW_MEDIUM.0 as i32,
            );
            let edit_tm = measure_font_metrics(edit_font.0);
            let (ix, iy, iw, ih) = compute_dpi_edit_inner_rect(edit_rc, &edit_tm, dpi);
            assert!(ix > edit_rc.left && ix + iw < edit_rc.right);
            assert!(iy > edit_rc.top && iy + ih <= edit_rc.bottom - s(2).max(2));

            unsafe {
                let dc = OwnedDc(CreateCompatibleDC(None));
                let f_pill =
                    FontPair::new(dc.0, s(PILL_CJK_PX), s(PILL_LATIN_PX), FW_MEDIUM.0 as i32);

                // Verify `-10`, `+10`, `-1`, `+1` fit comfortably inside the 6-control stepper pills
                assert!(
                    measure_runs_width(dc.0, &f_pill, "+10")
                        <= (r6.coarse_plus.right - r6.coarse_plus.left) - s(6)
                );
                assert!(
                    measure_runs_width(dc.0, &f_pill, "-10")
                        <= (r6.coarse_minus.right - r6.coarse_minus.left) - s(6)
                );
                assert!(measure_runs_width(dc.0, &f_pill, "+1") <= (fp.right - fp.left) - s(6));
                assert!(measure_runs_width(dc.0, &f_pill, "-1") <= (fm.right - fm.left) - s(6));
                assert!(
                    measure_runs_width(dc.0, &f_pill, "+50")
                        <= (r4.coarse_plus.right - r4.coarse_plus.left) - s(8)
                );

                // 7 polling rates (125..8000) fit on 1 row
                let poll_rects = split_row_rects(dx0, dx1, 0, pill_h, 7, gap_x);
                assert!(
                    measure_runs_width(dc.0, &f_pill, "8000")
                        <= (poll_rects[0].right - poll_rects[0].left) - s(4)
                );

                // 11 LOD stops (6 columns per row) fit `"1.7mm"`
                let lod_rects = split_row_rects(dx0, dx1, 0, pill_h, 6, gap_x);
                assert!(
                    measure_runs_width(dc.0, &f_pill, "1.7mm")
                        <= (lod_rects[0].right - lod_rects[0].left) - s(2)
                );

                // 6 bare DPI stages (3 columns per row) fit `"12800"` cleanly without stage prefixes
                let stage_rects = split_row_rects(dx0, dx1, 0, pill_h, 3, gap_x);
                assert!(
                    measure_runs_width(dc.0, &f_pill, "12800")
                        <= (stage_rects[0].right - stage_rects[0].left) - s(8)
                );

                // 8 debounce pills on Scyrox64 (bare numbers `0..30`) fit on 1 row
                let deb8_rects = split_row_rects(dx0, dx1, 0, pill_h, 8, gap_x);
                assert!(
                    measure_runs_width(dc.0, &f_pill, "30")
                        <= (deb8_rects[0].right - deb8_rects[0].left) - s(4)
                );

                // 3 Sensor toggles fit in both ZH & EN
                let sensor_rects = split_row_rects(dx0, dx1, 0, pill_h, 3, gap_x);
                let sensor_w = sensor_rects[0].right - sensor_rects[0].left;
                for lang in [Lang::Zh, Lang::En] {
                    let tr = i18n::strings(lang);
                    for label in [
                        tr.sensor_pill_ms,
                        tr.sensor_pill_angle,
                        tr.sensor_pill_ripple,
                    ] {
                        assert!(
                            measure_runs_width(dc.0, &f_pill, label) <= sensor_w - s(4),
                            "sensor pill '{label}' overflow for {lang:?} at {dpi} DPI"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn respects_can_edit_dpi_lock_and_computes_multi_device_scroll_metrics() {
        use crate::protocol::write_capabilities;
        use crate::registry::{Brand, DeviceSpec, ProtocolKind};

        // Huan / Huan M temporary special DPI lock (`0x97` active) disables DPI editing
        // while keeping polling rate / LOD / sleep / debounce / sensor writable.
        let huan_spec = DeviceSpec {
            vid: 0x36A7,
            pid: 0xA863,
            default_name: "WLmouse Huan",
            brand: Brand::Wlmouse,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Wlmouse,
            default_sensor: SensorKind::Wlmouse30k,
        };
        let locked_info = DriverInfo {
            active_dpi: Some(1200),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200]),
            polling_rate_hz: Some(2000),
            lod_mm: Some(1.0),
            sleep_secs: Some(60),
            debounce_ms: Some(4),
            motion_sync: Some(true),
            sensor_kind: Some(SensorKind::Wlmouse30k),
            max_polling_rate_hz: Some(8000),
            wlmouse_temp_dpi_lock: true,
            ..Default::default()
        };
        let locked_caps = write_capabilities(&huan_spec, &locked_info);
        assert!(locked_caps.writable);
        assert!(!locked_caps.can_edit_dpi);

        let huan_card = FlyoutCard {
            device_key: "wl_huan".into(),
            hid_path: Some(r"\\?\hid#vid_36a7&pid_a863#huan".into()),
            device_index: 0xFF,
            vid_pid: (0x36A7, 0xA863),
            name: "WLmouse Huan".into(),
            percent: Some(88),
            voltage_mv: None,
            charging: false,
            online: true,
            loading_driver: false,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Wlmouse,
            driver: Some(locked_info),
            caps: locked_caps,
        };
        assert!(!is_param_editable(&huan_card, ParamKind::Dpi));
        assert!(is_param_editable(&huan_card, ParamKind::Polling));
        assert!(is_param_editable(&huan_card, ParamKind::Lod));
        assert!(
            locate_dpi_edit_rect(
                std::slice::from_ref(&huan_card),
                Some(ExpandedSection {
                    card_idx: 0,
                    kind: ParamKind::Dpi,
                }),
                FLYOUT_LOGICAL_WIDTH,
                0,
                96,
                Lang::Zh,
            )
            .is_none()
        );

        // Multi-device overflow: 5 full cards exceed a 1080p work area at both 96 & 144 DPI,
        // clamping window height cleanly inside work area and exposing positive `max_scroll`.
        let cards: Vec<FlyoutCard> = (0..5)
            .map(|i| FlyoutCard {
                device_key: format!("mouse_{i}"),
                ..huan_card.clone()
            })
            .collect();
        for &(dpi, work_bottom) in &[(96u32, 1032i32), (144u32, 1008i32)] {
            let work = RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: work_bottom,
            };
            let m1 = compute_flyout_metrics(&cards[..1], None, work, dpi, Lang::Zh);
            assert_eq!(
                m1.max_scroll, 0,
                "single card must never scroll at {dpi} DPI"
            );

            let m5 = compute_flyout_metrics(&cards, None, work, dpi, Lang::Zh);
            assert!(m5.height <= work_bottom - scale_px(24, dpi));
            assert!(
                m5.max_scroll > 0,
                "5 cards must enable vertical scrolling at {dpi} DPI"
            );
            assert_eq!(m5.viewport_height, m5.height - scale_px(FOOTER_H, dpi));

            // Expanding polling drawer on bottom card yields valid un-scrolled drawer span.
            let ex = Some(ExpandedSection {
                card_idx: 4,
                kind: ParamKind::Polling,
            });
            let (row_top, drawer_bot) =
                locate_expanded_drawer_span(&cards, ex, dpi, Lang::Zh).expect("drawer span");
            assert!(drawer_bot > row_top);
            assert!(drawer_bot > m5.viewport_height);
        }
    }

    #[test]
    fn multi_device_hit_testing_and_scroll_offset_route_second_card_accurately() {
        use crate::protocol::write_capabilities;
        use crate::registry::{Brand, DeviceSpec, ProtocolKind};

        let scyrox_spec = DeviceSpec {
            vid: 0x395A,
            pid: 0x000E,
            default_name: "Scyrox V8s",
            brand: Brand::Scyrox,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Scyrox64,
            default_sensor: SensorKind::Native,
        };
        let scyrox_info = DriverInfo {
            active_dpi: Some(1600),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 1600, 3200, 6400]),
            polling_rate_hz: Some(4000),
            lod_mm: Some(1.0),
            sleep_secs: Some(120),
            debounce_ms: Some(4),
            motion_sync: Some(true),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            ..Default::default()
        };
        let scyrox_card = FlyoutCard {
            device_key: "395a_000e".into(),
            hid_path: Some(r"\\?\hid#vid_395a&pid_000e#v8s".into()),
            device_index: 0xFF,
            vid_pid: (0x395A, 0x000E),
            name: "Scyrox V8s".into(),
            percent: Some(72),
            voltage_mv: None,
            charging: false,
            online: true,
            loading_driver: false,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Scyrox64,
            caps: write_capabilities(&scyrox_spec, &scyrox_info),
            driver: Some(scyrox_info),
        };

        let tenz_spec = DeviceSpec {
            vid: 0x3710,
            pid: 0x5504,
            default_name: "Pulsar TenZ 2.0 Mini Misty Blue",
            brand: Brand::Pulsar,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::Pulsar3955,
        };
        let tenz_info = DriverInfo {
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200, 6400, 12800]),
            polling_rate_hz: Some(2000),
            lod_mm: Some(0.7),
            sleep_secs: Some(30),
            debounce_ms: Some(4),
            motion_sync: Some(false),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            sensor_kind: Some(SensorKind::Pulsar3955),
            max_polling_rate_hz: Some(8000),
            ..Default::default()
        };
        let tenz_card = FlyoutCard {
            device_key: "addr_2d7ca5".into(),
            hid_path: Some(r"\\?\hid#vid_3710&pid_5504#tenz".into()),
            device_index: 0xFF,
            vid_pid: (0x3710, 0x5504),
            name: "Pulsar TenZ 2.0 Mini Misty Blue".into(),
            percent: Some(85),
            voltage_mv: Some(4040),
            charging: false,
            online: true,
            loading_driver: false,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            caps: write_capabilities(&tenz_spec, &tenz_info),
            driver: Some(tenz_info),
        };

        let dual = vec![scyrox_card.clone(), tenz_card.clone()];
        for &dpi in &[96u32, 144u32] {
            let work = RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032,
            };
            let m = compute_flyout_metrics(&dual, None, work, dpi, Lang::Zh);
            let (boxes, edit_rc) =
                build_flyout_hit_boxes(&dual, None, m.width, m.viewport_height, 0, dpi, Lang::Zh);
            assert!(edit_rc.is_none());

            // Both Card 0 (Scyrox V8s) and Card 1 (Pulsar TenZ 2.0) expose clickable DPI & Polling cells.
            let c0_dpi = boxes
                .iter()
                .find(|hb| hb.action == HitAction::ToggleSection(0, ParamKind::Dpi))
                .expect("Card 0 DPI cell must exist");
            let c1_dpi = boxes
                .iter()
                .find(|hb| hb.action == HitAction::ToggleSection(1, ParamKind::Dpi))
                .expect("Card 1 DPI cell must exist");
            assert!(c1_dpi.rect.top > c0_dpi.rect.bottom);
            assert_eq!(
                hit_test_boxes(
                    &boxes,
                    (c1_dpi.rect.left + c1_dpi.rect.right) / 2,
                    (c1_dpi.rect.top + c1_dpi.rect.bottom) / 2,
                )
                .map(|hb| hb.action),
                Some(HitAction::ToggleSection(1, ParamKind::Dpi))
            );

            // Expand DPI on Card 1 (2nd card) -> verify DPI stage pills, ±1/±10 steppers, submit, and EDIT rect.
            let ex1 = Some(ExpandedSection {
                card_idx: 1,
                kind: ParamKind::Dpi,
            });
            let m_ex = compute_flyout_metrics(&dual, ex1, work, dpi, Lang::Zh);
            let scroll = m_ex.max_scroll; // scroll all the way down so Card 1 drawer is fully in viewport
            let (boxes_ex, edit_rc_ex) = build_flyout_hit_boxes(
                &dual,
                ex1,
                m_ex.width,
                m_ex.viewport_height,
                scroll,
                dpi,
                Lang::Zh,
            );
            let edit_rc_ex = edit_rc_ex.expect("Card 1 DPI EDIT rect must be visible");
            assert!(edit_rc_ex.top >= 0 && edit_rc_ex.bottom <= m_ex.viewport_height);

            // Every hitbox must stay strictly clipped inside `[0, viewport_height)`.
            assert!(
                boxes_ex
                    .iter()
                    .all(|hb| hb.rect.top >= 0 && hb.rect.bottom <= m_ex.viewport_height)
            );

            // Verify clicking Card 1's `+1` stepper and Stage 4 pill route specifically to `card_idx == 1`.
            let plus1 = boxes_ex
                .iter()
                .find(|hb| hb.action == HitAction::DpiStep(1, 1))
                .expect("Card 1 +1 DPI button must exist");
            assert_eq!(
                hit_test_boxes(
                    &boxes_ex,
                    (plus1.rect.left + plus1.rect.right) / 2,
                    (plus1.rect.top + plus1.rect.bottom) / 2,
                )
                .map(|hb| hb.action),
                Some(HitAction::DpiStep(1, 1))
            );

            let stage4 = boxes_ex
                .iter()
                .find(|hb| hb.action == HitAction::Write(1, WriteParam::ActiveDpiStage(4)))
                .expect("Card 1 stage 4 pill must exist");
            assert_eq!(
                hit_test_boxes(
                    &boxes_ex,
                    (stage4.rect.left + stage4.rect.right) / 2,
                    (stage4.rect.top + stage4.rect.bottom) / 2,
                )
                .map(|hb| hb.action),
                Some(HitAction::Write(1, WriteParam::ActiveDpiStage(4)))
            );
        }

        // Remapping expanded drawer when card order changes (e.g. clicked focus or async wake)
        // preserves the open section on the exact same physical mouse by `device_key`.
        let reordered = vec![tenz_card.clone(), scyrox_card.clone()];
        let remapped = remap_expanded_after_cards_update(
            &dual,
            &reordered,
            Some(ExpandedSection {
                card_idx: 1,
                kind: ParamKind::Polling,
            }),
        );
        assert_eq!(
            remapped,
            Some(ExpandedSection {
                card_idx: 0,
                kind: ParamKind::Polling,
            })
        );
    }

    #[test]
    fn settings_view_keeps_constant_height_disables_widget_size_and_lays_out_toggles() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let widget_prefs = FlyoutPrefs {
            display_mode: DisplayMode::TaskbarWidget,
            widget_size: WidgetSize::Standard,
            poll_interval_mins: 10,
            language: Lang::Zh,
            show_sleeping: true,
            autostart: false,
        };
        let tray_prefs = FlyoutPrefs {
            display_mode: DisplayMode::TrayIconOnly,
            ..widget_prefs
        };

        for &dpi in &[96u32, 144u32] {
            let s = |v: i32| scale_px(v, dpi);
            let m_widget = compute_flyout_metrics_for_view(
                FlyoutView::Settings,
                &[],
                None,
                widget_prefs,
                work,
                dpi,
                Lang::Zh,
            );
            let m_tray = compute_flyout_metrics_for_view(
                FlyoutView::Settings,
                &[],
                None,
                tray_prefs,
                work,
                dpi,
                Lang::Zh,
            );

            assert_eq!(m_widget.max_scroll, 0);
            assert_eq!(m_tray.max_scroll, 0);
            // Card height stays 100% constant when toggling display mode so cursor never shifts.
            assert_eq!(
                m_widget.height, m_tray.height,
                "Settings view height must stay constant across modes at {dpi} DPI"
            );

            let boxes_w = build_settings_hit_boxes(
                widget_prefs,
                m_widget.width,
                m_widget.viewport_height,
                0,
                dpi,
            );
            let boxes_t =
                build_settings_hit_boxes(tray_prefs, m_tray.width, m_tray.viewport_height, 0, dpi);

            // Back(1) + DisplayMode(2) + WidgetSize(3) + Poll(3) + Lang(2) + ToggleRows(2) = 13 hits
            assert_eq!(boxes_w.len(), 13);
            // In Tray-only mode, WidgetSize stays softly rendered in place but exposes 0 hit boxes (10 hits)
            assert_eq!(boxes_t.len(), 10);
            assert!(
                boxes_w
                    .iter()
                    .any(|hb| hb.action
                        == HitAction::Pref(PrefAction::WidgetSize(WidgetSize::Large)))
            );
            assert!(
                !boxes_t
                    .iter()
                    .any(|hb| matches!(hb.action, HitAction::Pref(PrefAction::WidgetSize(_))))
            );

            // Both Win11 toggle rows stay strictly stacked vertically without overlap
            let sleep_row = boxes_w
                .iter()
                .find(|hb| hb.action == HitAction::Pref(PrefAction::ToggleShowSleeping))
                .expect("Show sleeping toggle row");
            let auto_row = boxes_w
                .iter()
                .find(|hb| hb.action == HitAction::Pref(PrefAction::ToggleAutostart))
                .expect("Autostart toggle row");
            assert!(auto_row.rect.top >= sleep_row.rect.bottom);

            // Every hitbox resolves cleanly at its geometric center.
            for hb in &boxes_w {
                let cx = (hb.rect.left + hb.rect.right) / 2;
                let cy = (hb.rect.top + hb.rect.bottom) / 2;
                assert_eq!(
                    hit_test_boxes(&boxes_w, cx, cy).map(|h| h.action),
                    Some(hb.action)
                );
            }

            // Bilingual text fit check for header Back pill, 2/3-col pills, and toggle row labels.
            let ix0 = s(12) + s(14);
            let ix1 = m_widget.width - s(12) - s(14);
            let two_col_w = split_row_rects(ix0, ix1, 0, s(PILL_H), 2, s(PILL_GAP_X))[0];
            let three_col_w = split_row_rects(ix0, ix1, 0, s(PILL_H), 3, s(PILL_GAP_X))[0];
            let w2 = two_col_w.right - two_col_w.left;
            let w3 = three_col_w.right - three_col_w.left;
            let toggle_lbl_w = (ix1 - ix0) - s(SETTINGS_TOGGLE_W) - s(10);

            unsafe {
                let dc = OwnedDc(CreateCompatibleDC(None));
                let f_pill =
                    FontPair::new(dc.0, s(PILL_CJK_PX), s(PILL_LATIN_PX), FW_MEDIUM.0 as i32);
                let f_val = FontPair::new(dc.0, s(VAL_CJK_PX), s(VAL_LATIN_PX), FW_MEDIUM.0 as i32);
                for lang in [Lang::Zh, Lang::En] {
                    let tr = i18n::strings(lang);
                    assert!(
                        measure_runs_width(dc.0, &f_pill, tr.flyout_back_btn)
                            <= s(SETTINGS_BACK_PILL_W) - s(8),
                        "back pill overflow for {lang:?} at {dpi} DPI"
                    );
                    for label in [
                        tr.menu_mode_widget,
                        tr.menu_mode_tray,
                        tr.menu_lang_zh,
                        tr.menu_lang_en,
                    ] {
                        assert!(
                            measure_runs_width(dc.0, &f_pill, label) <= w2 - s(8),
                            "2-col settings pill '{label}' overflow for {lang:?} at {dpi} DPI"
                        );
                    }
                    for label in [
                        tr.menu_size_compact,
                        tr.menu_size_standard,
                        tr.menu_size_large,
                        tr.menu_poll_5,
                        tr.menu_poll_10,
                        tr.menu_poll_15,
                    ] {
                        assert!(
                            measure_runs_width(dc.0, &f_pill, label) <= w3 - s(8),
                            "3-col settings pill '{label}' overflow for {lang:?} at {dpi} DPI"
                        );
                    }
                    for label in [tr.menu_show_sleeping, tr.menu_autostart] {
                        assert!(
                            measure_runs_width(dc.0, &f_val, label) <= toggle_lbl_w,
                            "toggle row label '{label}' overflow for {lang:?} at {dpi} DPI"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn turbo_20k_drawer_and_balanced_grid_layout_fit_at_96_and_144_dpi() {
        use crate::protocol::SensorMode;

        let base_info = DriverInfo {
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600]),
            polling_rate_hz: Some(2000),
            lod_mm: Some(0.7),
            sleep_secs: Some(60),
            debounce_ms: Some(4),
            motion_sync: Some(false),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            mouse_firmware: Some("v5.09".into()),
            dongle_firmware: Some("v5.08".into()),
            // Even when protocol reports `sensor_mode` for CLI diagnostics, Flyout MUST NOT display it.
            sensor_mode: Some(SensorMode::Corded),
            turbo_20k: None,
            ..Default::default()
        };

        // 1. Device without 20K: classic compact 6-tile grid (3 full 2-col rows) + full-width Sensor (4 rows).
        let base_items = build_param_items(&base_info, Lang::Zh);
        assert!(!base_items.iter().any(|(k, _, _)| *k == ParamKind::Turbo20k));
        let base_rows = layout_param_rows(base_items);
        assert_eq!(base_rows.len(), 4);
        assert!(
            base_rows[..3]
                .iter()
                .all(|r| !r.full_width && r.right.is_some())
        );
        assert!(base_rows[3].full_width && base_rows[3].left.0 == ParamKind::Sensor);

        // 2. Device WITH 20K + Firmware (6 normal items -> even): 20K becomes a clean full-width row
        // directly above Sensor so there is NEVER an awkward half-empty 2-column row!
        let mut info_with_20k = base_info.clone();
        info_with_20k.turbo_20k = Some(true);
        let rows_with_fw = layout_param_rows(build_param_items(&info_with_20k, Lang::Zh));
        assert_eq!(rows_with_fw.len(), 5);
        assert!(
            rows_with_fw[..3]
                .iter()
                .all(|r| !r.full_width && r.right.is_some())
        );
        assert!(rows_with_fw[3].full_width && rows_with_fw[3].left.0 == ParamKind::Turbo20k);
        assert!(rows_with_fw[4].full_width && rows_with_fw[4].left.0 == ParamKind::Sensor);

        // 3. Device WITH 20K and WITHOUT Firmware (5 normal items -> odd): 20K pairs cleanly
        // into row 3's right column (`[Debounce | 20K Mode]`), keeping 4 compact balanced rows!
        let mut info_no_fw = info_with_20k.clone();
        info_no_fw.mouse_firmware = None;
        info_no_fw.dongle_firmware = None;
        let rows_no_fw = layout_param_rows(build_param_items(&info_no_fw, Lang::Zh));
        assert_eq!(rows_no_fw.len(), 4);
        assert!(
            rows_no_fw[..3]
                .iter()
                .all(|r| !r.full_width && r.right.is_some())
        );
        assert_eq!(rows_no_fw[2].left.0, ParamKind::Debounce);
        assert_eq!(rows_no_fw[2].right.as_ref().unwrap().0, ParamKind::Turbo20k);
        assert!(rows_no_fw[3].full_width && rows_no_fw[3].left.0 == ParamKind::Sensor);

        // 4. Writable Turbo20k drawer height, card delta & hit boxes.
        let card_writable = FlyoutCard {
            device_key: "wl_v2".into(),
            hid_path: None,
            device_index: 0xFF,
            vid_pid: (0x36A7, 0xA856),
            name: "WLmouse Beast X V2".into(),
            percent: Some(88),
            voltage_mv: None,
            charging: false,
            online: true,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Wlmouse,
            driver: Some(info_with_20k),
            caps: WriteCaps {
                writable: true,
                polling_rates: vec![1000, 2000, 4000, 8000],
                can_turbo_20k: true,
                turbo_links_perf_mode: true,
                ..Default::default()
            },
            loading_driver: false,
        };

        let expected_h = DRAWER_TOP_GAP
            + DRAWER_PAD_TOP
            + PILL_H
            + DRAWER_HINT_GAP
            + DRAWER_HINT_H
            + DRAWER_PAD_BOT
            + DRAWER_BOT_GAP;
        assert_eq!(
            drawer_logical_height(&card_writable, ParamKind::Turbo20k),
            expected_h
        );
        assert_eq!(
            card_logical_height(
                &card_writable,
                0,
                Some(ExpandedSection {
                    card_idx: 0,
                    kind: ParamKind::Turbo20k,
                }),
                Lang::Zh
            ),
            card_logical_height(&card_writable, 0, None, Lang::Zh) + expected_h
        );

        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let m_turbo = compute_flyout_metrics(
            std::slice::from_ref(&card_writable),
            Some(ExpandedSection {
                card_idx: 0,
                kind: ParamKind::Turbo20k,
            }),
            work,
            96,
            Lang::Zh,
        );
        let (boxes_turbo, _) = build_flyout_hit_boxes(
            std::slice::from_ref(&card_writable),
            Some(ExpandedSection {
                card_idx: 0,
                kind: ParamKind::Turbo20k,
            }),
            m_turbo.width,
            m_turbo.viewport_height,
            0,
            96,
            Lang::Zh,
        );
        assert!(
            boxes_turbo
                .iter()
                .any(|hb| hb.action == HitAction::Write(0, WriteParam::Turbo20k(false)))
        );
        assert!(
            boxes_turbo
                .iter()
                .any(|hb| hb.action == HitAction::Write(0, WriteParam::Turbo20k(true)))
        );

        // 5. Read-only locked Turbo20k (e.g. unverified ATK sub-model): drawer opens to explain
        // the read-only guard, while registering ZERO write hit boxes!
        let mut info_ro = base_info;
        info_ro.turbo_20k = Some(false);
        let card_ro = FlyoutCard {
            device_key: "atk_unv".into(),
            hid_path: None,
            device_index: 0xFF,
            vid_pid: (0x373B, 0x11D9),
            name: "ATK F1 Ultimate 2.0+".into(),
            percent: Some(72),
            voltage_mv: None,
            charging: false,
            online: true,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            driver: Some(info_ro),
            caps: WriteCaps {
                writable: true,
                can_turbo_20k: false,
                turbo_20k_lock: Some(PerfLockReason::UnverifiedModel),
                ..Default::default()
            },
            loading_driver: false,
        };
        assert!(is_param_editable(&card_ro, ParamKind::Turbo20k));
        let m_ro = compute_flyout_metrics(
            std::slice::from_ref(&card_ro),
            Some(ExpandedSection {
                card_idx: 0,
                kind: ParamKind::Turbo20k,
            }),
            work,
            96,
            Lang::En,
        );
        let (boxes_ro, _) = build_flyout_hit_boxes(
            std::slice::from_ref(&card_ro),
            Some(ExpandedSection {
                card_idx: 0,
                kind: ParamKind::Turbo20k,
            }),
            m_ro.width,
            m_ro.viewport_height,
            0,
            96,
            Lang::En,
        );
        assert!(
            !boxes_ro
                .iter()
                .any(|hb| matches!(hb.action, HitAction::Write(_, _))),
            "read-only locked 20K drawer must never register write hit boxes"
        );

        // 6. 96 & 144 DPI pixel-width fit checks for all ZH/EN 20K keys, pills, hints & lock lines.
        for &dpi in &[96u32, 144u32] {
            let s = |v: i32| scale_px(v, dpi);
            let ix0 = s(12) + s(14);
            let ix1 = s(FLYOUT_LOGICAL_WIDTH) - s(12) - s(14);
            let col_w = ((ix1 - ix0) - s(10)) / 2;
            let dx0 = ix0 + s(DRAWER_INSET_X);
            let dx1 = ix1 - s(DRAWER_INSET_X);
            let drawer_inner_w = dx1 - dx0;
            let pill2_w = {
                let r = split_row_rects(dx0, dx1, 0, s(PILL_H), 2, s(PILL_GAP_X))[0];
                r.right - r.left
            };
            unsafe {
                let dc = OwnedDc(CreateCompatibleDC(None));
                let f_key =
                    FontPair::new(dc.0, s(KEY_CJK_PX), s(KEY_LATIN_PX), FW_REGULAR.0 as i32);
                let f_val = FontPair::new(dc.0, s(VAL_CJK_PX), s(VAL_LATIN_PX), FW_MEDIUM.0 as i32);
                let f_pill =
                    FontPair::new(dc.0, s(PILL_CJK_PX), s(PILL_LATIN_PX), FW_MEDIUM.0 as i32);
                for lang in [Lang::Zh, Lang::En] {
                    let tr = i18n::strings(lang);
                    assert!(
                        measure_runs_width(dc.0, &f_key, tr.param_turbo_20k) <= col_w,
                        "param key '{}' overflow for {lang:?} at {dpi} DPI",
                        tr.param_turbo_20k
                    );
                    for val in [tr.turbo_val_off, tr.turbo_val_on] {
                        assert!(
                            measure_runs_width(dc.0, &f_val, val) <= col_w,
                            "20K grid value '{val}' overflow for {lang:?} at {dpi} DPI"
                        );
                    }
                    for lbl in [tr.turbo_pill_off, tr.turbo_pill_on] {
                        assert!(
                            measure_runs_width(dc.0, &f_pill, lbl) <= pill2_w - s(8),
                            "2-col 20K pill '{lbl}' overflow for {lang:?} at {dpi} DPI"
                        );
                    }
                    for hint in [
                        tr.turbo_hint_20k,
                        tr.turbo_hint_linked,
                        tr.lock_unverified,
                        tr.lock_readonly_proto,
                        tr.lock_fw_unsupported,
                    ] {
                        let w = measure_runs_width(dc.0, &f_key, hint);
                        assert!(
                            w <= drawer_inner_w,
                            "drawer hint '{hint}' width {w}px exceeds {drawer_inner_w}px for {lang:?} at {dpi} DPI"
                        );
                    }
                    // Also verify card-level ReadOnlyNotice strings fit cleanly inside card inner width
                    let f_sub =
                        FontPair::new(dc.0, s(SUB_CJK_PX), s(SUB_LATIN_PX), FW_REGULAR.0 as i32);
                    for notice in [
                        ReadOnlyNotice::DriverlessHardware,
                        ReadOnlyNotice::OnboardProfileMode,
                        ReadOnlyNotice::ReadOnlySubmodel,
                    ] {
                        let txt = readonly_notice_text(notice, lang);
                        let nw = measure_runs_width(dc.0, &f_sub, txt);
                        assert!(
                            nw <= ix1 - ix0,
                            "readonly notice '{txt}' width {nw}px exceeds {}px for {lang:?} at {dpi} DPI",
                            ix1 - ix0
                        );
                    }
                }
            }
        }

        // 7. Read-only notice card layout: Logitech OnboardProfileMode adds +22px banner below readable grid
        let logi_onboard = FlyoutCard {
            device_key: "logi_a1b2c3d4".into(),
            hid_path: None,
            device_index: 1,
            vid_pid: (0x046D, 0xC547),
            name: "Logitech PRO X SUPERLIGHT 2".into(),
            percent: Some(92),
            voltage_mv: None,
            charging: false,
            online: true,
            loading_driver: false,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Logitech,
            driver: Some(DriverInfo {
                active_dpi: Some(1600),
                active_dpi_stage: Some(1),
                polling_rate_hz: Some(1000),
                logi_onboard_locked: true,
                ..Default::default()
            }),
            caps: WriteCaps {
                writable: false,
                readonly_notice: Some(ReadOnlyNotice::OnboardProfileMode),
                ..Default::default()
            },
        };
        let logi_plain = FlyoutCard {
            caps: WriteCaps::default(),
            ..logi_onboard.clone()
        };
        assert_eq!(
            card_logical_height(&logi_onboard, 0, None, Lang::Zh),
            card_logical_height(&logi_plain, 0, None, Lang::Zh) + 22
        );
        assert!(!is_param_editable(&logi_onboard, ParamKind::Dpi));
        assert!(!is_param_editable(&logi_onboard, ParamKind::Polling));
    }
}
