//! Stage 2 Win32 system tray icon & power-saving single-threaded background scheduler.
//!
//! Architecture constraints:
//! - Single-threaded Win32 message loop (`GetMessageW`) + `SetTimer` (zero per-device threads).
//! - Hidden top-level overlapped window (NOT `HWND_MESSAGE`) so it receives `TaskbarCreated`,
//!   `WM_DEVICECHANGE`, `WM_POWERBROADCAST`, and `WM_SETTINGCHANGE`.
//! - Fixed `GUID` (`NIF_GUID`) + `NIM_MODIFY` updates; destroys every previous `HICON` immediately.
//! - Default 10-minute background poll calls ONLY `read_battery()`, guarded by `GetLastInputInfo()`
//!   (skips HID completely when system idle >= 3 minutes so sleeping mice are never woken).

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
    NO_ERROR, POINT, RECT, SetLastError, WPARAM,
};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::{GetTickCount, GetTickCount64};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{
    NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFY_ICON_MESSAGE,
    NOTIFY_ICON_STATE, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE,
    DBT_DEVNODES_CHANGED, DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W,
    DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW, HDEVNOTIFY,
    HICON, KillTimer, MF_SEPARATOR, MF_STRING, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    PostMessageW, PostQuitMessage, RegisterClassExW, RegisterDeviceNotificationW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TPM_BOTTOMALIGN,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, UnregisterDeviceNotification,
    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY, WM_DEVICECHANGE,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONUP, WM_NCCREATE, WM_NULL, WM_POWERBROADCAST,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_OVERLAPPED,
};
use windows::core::{BOOL, GUID, HRESULT, PCSTR, PCWSTR, s, w};

type FnShellNotifyIconW =
    unsafe extern "system" fn(NOTIFY_ICON_MESSAGE, *const NOTIFYICONDATAW) -> BOOL;
type FnShellNotifyIconGetRect =
    unsafe extern "system" fn(*const NOTIFYICONIDENTIFIER, *mut RECT) -> HRESULT;

struct Shell32Api {
    notify_icon: Option<FnShellNotifyIconW>,
    notify_icon_get_rect: Option<FnShellNotifyIconGetRect>,
}

/// Lazily loads `shell32.dll` ONLY when Tray Icon mode is actually invoked, keeping
/// `shell32.dll` + `combase.dll` + `shlwapi.dll` (~12 MB) unmapped in default Taskbar Widget mode.
fn shell32_api() -> &'static Shell32Api {
    static API: OnceLock<Shell32Api> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let Ok(hmod) = LoadLibraryW(w!("shell32.dll")) else {
            return Shell32Api {
                notify_icon: None,
                notify_icon_get_rect: None,
            };
        };
        let p_notify = GetProcAddress(hmod, PCSTR(s!("Shell_NotifyIconW").as_ptr()));
        let p_rect = GetProcAddress(hmod, PCSTR(s!("Shell_NotifyIconGetRect").as_ptr()));
        Shell32Api {
            notify_icon: p_notify.map(|f| std::mem::transmute::<_, FnShellNotifyIconW>(f)),
            notify_icon_get_rect: p_rect
                .map(|f| std::mem::transmute::<_, FnShellNotifyIconGetRect>(f)),
        }
    })
}

unsafe fn shell_notify_icon(msg: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> BOOL {
    match shell32_api().notify_icon {
        Some(f) => unsafe { f(msg, data as *const NOTIFYICONDATAW) },
        None => BOOL(0),
    }
}

unsafe fn shell_notify_icon_get_rect(ident: &NOTIFYICONIDENTIFIER) -> Option<RECT> {
    let f = shell32_api().notify_icon_get_rect?;
    let mut rc = RECT::default();
    let hr = unsafe { f(ident as *const NOTIFYICONIDENTIFIER, &mut rc as *mut RECT) };
    hr.is_ok().then_some(rc)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetProcessWorkingSetSize(
        hprocess: HANDLE,
        min_working_set: usize,
        max_working_set: usize,
    ) -> i32;
}

/// Hints Windows to trim cold startup/DLL/flyout pages out of the process Working Set
/// after the Flyout closes or startup initialization finishes.
pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

use crate::battery_state::{
    BatteryCache, SiblingEndpoint, default_cache_path, make_device_key, now_unix_secs,
    resolve_canonical_key, resolve_target_percent, smooth_battery_level,
};
use crate::console;
use crate::flyout::{
    FlyoutCard, FlyoutPrefs, FlyoutView, PrefAction, WM_FLYOUT_CLOSED, WM_FLYOUT_PREF_CHANGE,
    WM_FLYOUT_REFRESH, WM_FLYOUT_TOGGLE_LANG, WM_FLYOUT_WRITE, WriteErrKind,
    apply_card_write_result, close_flyout, format_local_hhmm, open_flyout,
    reanchor_and_focus_flyout, set_flyout_mode_switch_guard, should_suppress_reopen,
    switch_flyout_view, take_pending_prefs, take_pending_write, update_flyout,
    update_flyout_language, update_flyout_live, update_flyout_prefs,
};
use crate::hid::{HidCollection, enumerate_hid};
use crate::i18n::{self, Lang};
use crate::icon::{
    IconRenderResult, IconVisualState, TrayDeviceBadge, brand_accent_color,
    enable_per_monitor_dpi_v2, is_taskbar_light_theme, query_tray_icon_size,
    render_tray_icon_with_badge,
};
use crate::protocol::{
    BatteryInfo, DriverInfo, ProtocolError, WriteCaps, WriteParam, collection_dedup_key,
    collection_matches, collection_priority, poll_endpoint_devices, read_driver_info,
    write_capabilities, write_param_and_readback_slot,
};
use crate::registry::{
    Brand, ConnectionMode, CustomDevice, DeviceSpec, ProtocolKind, load_custom_devices_next_to_exe,
    resolve_device, short_taskbar_name, tray_device_tag,
};
use crate::settings::{
    AppSettings, DisplayMode, WidgetSize, default_settings_path, is_autostart_enabled,
    normalize_poll_interval_mins, set_autostart_enabled,
};
use crate::widget::{
    TaskbarWidget, WM_WIDGET_CLICK, WM_WIDGET_CONTEXTMENU, WM_WIDGET_HOVER, WM_WIDGET_LAYOUT,
    WidgetDiag,
};
use crate::widget_render::WidgetSlot;

/// Idle threshold above which background polls are skipped: 3 minutes (180,000 ms).
pub const IDLE_SKIP_MS: u64 = 3 * 60 * 1000;
/// Hot-plug (`WM_DEVICECHANGE`) / resume (`WM_POWERBROADCAST`) debounce delay (800 ms).
pub const DEVICE_DEBOUNCE_MS: u32 = 800;
/// Lightweight taskbar geometry check interval (2s; zero HID/GDI work when TrayNotifyWnd hasn't moved).
const LAYOUT_CHECK_MS: u32 = 2000;

const WM_FLYOUT_WRITE_DONE: u32 = WM_APP + 11;
const WM_ASYNC_PROBE_DONE: u32 = WM_APP + 12;
/// Independent callback message range for up to `MAX_TRAY_SLOTS` multi-device tray icons.
const MAX_TRAY_SLOTS: usize = 8;
const WM_TRAY_ICON_BASE: u32 = WM_APP + 20;
const TIMER_POLL_ID: usize = 1;
const TIMER_DEBOUNCE_ID: usize = 2;
const TIMER_LAYOUT_ID: usize = 3;
const IDM_REFRESH: usize = 1001;
const IDM_PREFERENCES: usize = 1002;
const IDM_EXIT: usize = 1003;
const FALLBACK_ICON_UID_BASE: u32 = 1;

/// Standard Windows `GUID_DEVINTERFACE_HID` (`{4D1E55B2-F16F-11CF-88CB-001111000030}`).
const GUID_DEVINTERFACE_HID: GUID = GUID::from_u128(0x4d1e55b2_f16f_11cf_88cb_001111000030);

/// Deterministic fixed `NIF_GUID` table for up to 8 simultaneous tray icon slots (distinct for
/// Debug vs Release so `target\debug` and `target\release` never collide; slot 0 preserves the
/// original GUID so existing Win11 pinned tray settings stay intact).
#[cfg(not(debug_assertions))]
const TRAY_ICON_GUIDS: [GUID; MAX_TRAY_SLOTS] = [
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d2),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d4),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d6),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d8),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4da),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4dc),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4de),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4e0),
];
#[cfg(debug_assertions)]
const TRAY_ICON_GUIDS: [GUID; MAX_TRAY_SLOTS] = [
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d3),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d5),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d7),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d9),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4db),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4dd),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4df),
    GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4e1),
];

/// Logical wireless mouse state tracked in tray memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedDevice {
    pub key: String,
    /// Exact Windows HID collection path of the winning active endpoint (1-to-1 write routing).
    pub hid_path: Option<String>,
    /// Protocol slot index (`0xFF` default; `1..=6` for multi-slot Logitech receivers).
    pub device_index: u8,
    pub vid_pid: (u16, u16),
    pub name: String,
    pub custom_short_name: Option<String>,
    pub is_custom_name: bool,
    pub percent: Option<u8>,
    pub voltage_mv: Option<u16>,
    pub charging: bool,
    pub online: bool,
    pub sleeping: bool,
    pub connection: ConnectionMode,
    pub brand: Brand,
    pub protocol: ProtocolKind,
}

/// Computes elapsed idle milliseconds from 32-bit `GetTickCount()` and `LASTINPUTINFO.dwTime`
/// (wraparound-safe across the 49.7-day u32 tick boundary).
pub fn compute_idle_ms(now_tick: u32, last_input_tick: u32) -> u64 {
    u64::from(now_tick.wrapping_sub(last_input_tick))
}

/// Returns `true` when the system has been idle >= 3 minutes and background HID polling MUST be skipped.
pub fn should_skip_poll_for_idle(idle_ms: u64) -> bool {
    idle_ms >= IDLE_SKIP_MS
}

/// Shortens built-in verbose model names for concise native tray Tooltips (keeps custom names intact).
pub fn shorten_tooltip_name(name: &str, is_custom: bool) -> String {
    let trimmed = name.trim();
    if is_custom || trimmed.is_empty() {
        return trimmed.to_string();
    }
    if trimmed.contains("TenZ 2.0") || trimmed.contains("TenZ Signature Edition 2.0") {
        return "TenZ 2.0".to_string();
    }
    if trimmed.contains("X2H CrazyLight") {
        return "X2H CrazyLight".to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("Scyrox ") {
        return rest.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("Pulsar ") {
        return rest.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("WLmouse ") {
        return rest.to_string();
    }
    trimmed.to_string()
}

/// Converts a single `TrackedDevice` into its `IconVisualState`.
pub const fn device_visual_state(d: &TrackedDevice) -> IconVisualState {
    IconVisualState {
        percent: d.percent,
        charging: d.online && d.charging,
        sleeping: d.sleeping || !d.online,
    }
}

/// Selects the ordered slice of mice to render in the taskbar widget / multi-tray slots.
/// When `show_sleeping` is `false`, hides sleeping devices (active mice only).
/// Always sorts strictly by stable device key (`a.key.cmp(&b.key)`) so mice NEVER jump left/right
/// on the taskbar when one enters or exits sleep (click-to-focus ordering happens only in Flyout).
pub fn select_displayed_devices(
    devices: &[TrackedDevice],
    show_sleeping: bool,
) -> Vec<&TrackedDevice> {
    let mut list: Vec<&TrackedDevice> = devices
        .iter()
        .filter(|d| show_sleeping || d.online)
        .collect();
    list.sort_by(|a, b| a.key.cmp(&b.key));
    list
}

/// Formats a detailed single-device tooltip (for hovering an individual taskbar slot or tray icon).
pub fn format_single_device_tooltip(d: &TrackedDevice, lang: Lang) -> String {
    let tr = i18n::strings(lang);
    let conn = d.connection.label(lang);
    let text = match (d.percent, d.online, d.charging) {
        (Some(p), true, true) => format!("{} : {p}% ({}, {conn})", d.name, tr.tooltip_charging),
        (Some(p), true, false) => format!("{} : {p}% ({conn})", d.name),
        (Some(p), false, _) => format!("{} : {p}% ({})", d.name, tr.tooltip_sleep),
        (None, false, _) => format!("{} : {}", d.name, tr.tooltip_sleep),
        (None, true, _) => format!("{} : -- ({conn})", d.name),
    };
    truncate_utf16(&text, 127)
}

/// Builds the ordered `WidgetSlot` list for the taskbar layered widget.
pub fn build_widget_slots(
    devices: &[TrackedDevice],
    show_sleeping: bool,
    lang: Lang,
) -> Vec<WidgetSlot> {
    let displayed = select_displayed_devices(devices, show_sleeping);
    let multi = displayed.len() >= 2;
    let combined_tip = if multi {
        String::new()
    } else {
        format_tooltip(devices, lang)
    };
    displayed
        .into_iter()
        .take(MAX_TRAY_SLOTS)
        .map(|d| WidgetSlot {
            device_key: d.key.clone(),
            short_name: short_taskbar_name(&d.name, d.custom_short_name.as_deref()),
            visual: device_visual_state(d),
            tooltip: if multi {
                format_single_device_tooltip(d, lang)
            } else {
                combined_tip.clone()
            },
        })
        .collect()
}

/// Selects the primary mouse index to display in the 1-slot taskbar icon:
/// prefers online (awake) mice over sleeping mice; among equals, prefers lowest battery %
/// (non-charging before charging on equal %).
#[cfg(test)]
pub fn pick_primary_device(devices: &[TrackedDevice]) -> Option<usize> {
    if devices.is_empty() {
        return None;
    }
    devices
        .iter()
        .enumerate()
        .min_by_key(|(_, d)| {
            (
                !d.online,                    // online (false) before sleeping (true)
                d.percent.is_none(),          // known % before unknown
                d.percent.unwrap_or(u8::MAX), // lowest % first
                d.charging,                   // discharging before charging on tie
            )
        })
        .map(|(idx, _)| idx)
}

/// Maps tracked devices to the 1-slot tray icon visual state.
#[cfg(test)]
pub fn primary_visual_state(devices: &[TrackedDevice]) -> IconVisualState {
    let Some(idx) = pick_primary_device(devices) else {
        return IconVisualState {
            percent: None,
            charging: false,
            sleeping: false,
        };
    };
    let d = &devices[idx];
    IconVisualState {
        percent: d.percent,
        charging: d.online && d.charging,
        sleeping: d.sleeping || !d.online,
    }
}

/// Merges a newly polled device entry into `list` by logical `key` (unifying wired + wireless
/// endpoints of the same mouse, preferring online/charging readings).
pub fn merge_tracked_device(list: &mut Vec<TrackedDevice>, incoming: TrackedDevice) {
    if let Some(existing) = list.iter_mut().find(|d| d.key == incoming.key) {
        let replace = (!existing.online && incoming.online)
            || (existing.online == incoming.online && incoming.charging && !existing.charging)
            || (existing.percent.is_none() && incoming.percent.is_some());
        if replace {
            let keep_custom = existing.is_custom_name && !incoming.is_custom_name;
            let prev_name = existing.name.clone();
            let prev_short = existing.custom_short_name.clone();
            *existing = incoming;
            if keep_custom {
                existing.name = prev_name;
                existing.is_custom_name = true;
            }
            if existing.custom_short_name.is_none() {
                existing.custom_short_name = prev_short;
            }
        } else {
            if incoming.online && incoming.charging {
                existing.charging = true;
            }
            if existing.hid_path.is_none() && incoming.hid_path.is_some() {
                existing.hid_path = incoming.hid_path;
                existing.vid_pid = incoming.vid_pid;
            }
            if existing.custom_short_name.is_none() && incoming.custom_short_name.is_some() {
                existing.custom_short_name = incoming.custom_short_name;
            }
        }
    } else {
        list.push(incoming);
    }
}

/// Formats the native Windows tray Tooltip (`<= 127` UTF-16 code units), listing all connected
/// wireless mice, e.g. `TenZ 2.0: 75% | V8s: 61%`.
pub fn format_tooltip(devices: &[TrackedDevice], lang: Lang) -> String {
    let tr = i18n::strings(lang);
    if devices.is_empty() {
        return tr.tooltip_no_device.to_string();
    }

    let mut parts = Vec::with_capacity(devices.len());
    for d in devices {
        let short = shorten_tooltip_name(&d.name, d.is_custom_name);
        let item = match (d.percent, d.online, d.charging) {
            (Some(p), true, true) => format!("{short}: {p}% ({})", tr.tooltip_charging),
            (Some(p), true, false) => format!("{short}: {p}%"),
            (Some(p), false, _) => format!("{short}: {p}% ({})", tr.tooltip_sleep),
            (None, false, _) => format!("{short}: {}", tr.tooltip_sleep),
            (None, true, _) => format!("{short}: --"),
        };
        parts.push(item);
    }

    let joined = parts.join(" | ");
    truncate_utf16(&joined, 127)
}

fn truncate_utf16(s: &str, max_units: usize) -> String {
    if s.encode_utf16().count() <= max_units {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let limit = max_units.saturating_sub(1);
    for ch in s.chars() {
        let w = ch.len_utf16();
        if used + w > limit {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn query_system_idle_ms() -> Option<u64> {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if !GetLastInputInfo(&mut lii).as_bool() {
            return None;
        }
        let now = GetTickCount();
        Some(compute_idle_ms(now, lii.dwTime))
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct AsyncWriteResult {
    flyout_gen: u64,
    flyout_hwnd_raw: isize,
    device_key: String,
    result: Result<(DriverInfo, WriteCaps), WriteErrKind>,
}

struct RawPolledEndpoint {
    vid: u16,
    pid: u16,
    hid_path: String,
    device_index: u8,
    canonical_key_override: Option<String>,
    dynamic_name: Option<String>,
    spec: DeviceSpec,
    resolved_name: String,
    custom_short: Option<String>,
    is_custom: bool,
    battery: Result<BatteryInfo, ProtocolError>,
    driver: Option<(DriverInfo, WriteCaps)>,
}

struct PollBatch {
    raw_reads: Vec<RawPolledEndpoint>,
    /// Active HID paths observed in this poll (used to keep sleeping multi-slot receiver mice visible).
    present_paths: Vec<String>,
}

struct AsyncProbeResult {
    probe_gen: u64,
    flyout_gen: u64,
    force_reset_flyout: bool,
    batch: PollBatch,
}

/// Checks whether a delayed `WM_FLYOUT_CLOSED` notification matches the currently open Flyout
/// window (preventing a closing Flyout A from clearing a freshly opened Flyout B).
fn should_clear_flyout_on_closed(active_hwnd: Option<HWND>, closed_raw: isize) -> bool {
    active_hwnd.is_some_and(|fh| fh.0 as isize == closed_raw)
}

/// Selects the exact HID collection for a hardware write:
/// 1. Exact `hid_path` match (disambiguates multiple mice sharing identical `(VID, PID)`).
/// 2. Exact `(vid, pid, connection)` fallback (handles USB re-enumeration after polling rate change).
/// 3. Historical `vid_pids` / `make_device_key` fallback.
fn select_write_collection<'a>(
    colls: &'a [HidCollection],
    custom_devices: &[CustomDevice],
    device_key: &str,
    hid_path: Option<&str>,
    vid_pid: (u16, u16),
    dev_conn: ConnectionMode,
    vid_pids: &[(u16, u16)],
) -> Option<(&'a HidCollection, DeviceSpec)> {
    // 1. Exact 1-to-1 physical HID path match first.
    if let Some(target_path) = hid_path {
        for coll in colls {
            if coll.path.eq_ignore_ascii_case(target_path)
                && let Some(resolved) = resolve_device(coll.vid, coll.pid, custom_devices)
                && collection_matches(coll, &resolved.spec)
            {
                return Some((coll, resolved.spec));
            }
        }
    }

    // 2. Exact `(vid, pid, connection)` match.
    if vid_pid != (0, 0) {
        for coll in colls {
            if coll.vid == vid_pid.0
                && coll.pid == vid_pid.1
                && let Some(resolved) = resolve_device(coll.vid, coll.pid, custom_devices)
                && collection_matches(coll, &resolved.spec)
                && resolved.spec.connection == dev_conn
            {
                return Some((coll, resolved.spec));
            }
        }
    }

    // 3. Fallback via remembered session `(vid, pid)` pairs or canonical key.
    for coll in colls {
        let Some(resolved) = resolve_device(coll.vid, coll.pid, custom_devices) else {
            continue;
        };
        if !collection_matches(coll, &resolved.spec) {
            continue;
        }
        let key_match = vid_pids.contains(&(coll.vid, coll.pid))
            || make_device_key(None, coll.vid, coll.pid) == device_key;
        if key_match && resolved.spec.connection == dev_conn {
            return Some((coll, resolved.spec));
        }
    }
    None
}

/// Polls all connected whitelisted/custom HID endpoints off-thread or synchronously.
/// Strictly runs only non-waking `read_battery()` on every endpoint; invokes `read_driver_info()`
/// ONLY when `fetch_drivers_for_online == true` AND the mouse already reported `online == true`.
fn poll_endpoints_blocking(
    custom_devices: &[CustomDevice],
    fetch_drivers_for_online: bool,
) -> PollBatch {
    let mut colls = enumerate_hid();
    colls.sort_by_key(|c| {
        resolve_device(c.vid, c.pid, custom_devices)
            .map(|r| collection_priority(c, &r.spec))
            .unwrap_or(1)
    });
    let mut seen_instances: Vec<String> = Vec::new();
    let mut raw_reads = Vec::new();
    let mut present_paths = Vec::new();

    for coll in &colls {
        let Some((spec, resolved_name, custom_short, is_custom)) =
            resolve_device(coll.vid, coll.pid, custom_devices).map(|r| {
                (
                    r.spec,
                    r.display_name.to_string(),
                    r.short_name.map(str::to_string),
                    r.is_custom,
                )
            })
        else {
            continue;
        };
        if !collection_matches(coll, &spec) {
            continue;
        }
        let instance_key = collection_dedup_key(coll, &spec);
        if seen_instances.iter().any(|k| k == &instance_key) {
            continue;
        }
        seen_instances.push(instance_key);
        present_paths.push(coll.path.clone());

        let slots = poll_endpoint_devices(coll, &colls, &spec, fetch_drivers_for_online);
        for slot in slots {
            raw_reads.push(RawPolledEndpoint {
                vid: coll.vid,
                pid: coll.pid,
                hid_path: coll.path.clone(),
                device_index: slot.device_index,
                canonical_key_override: slot.canonical_key,
                dynamic_name: slot.dynamic_name,
                spec,
                resolved_name: resolved_name.clone(),
                custom_short: custom_short.clone(),
                is_custom,
                battery: slot.battery,
                driver: slot.driver,
            });
        }
    }
    PollBatch {
        raw_reads,
        present_paths,
    }
}

fn classify_write_error(err: &ProtocolError) -> WriteErrKind {
    match err {
        ProtocolError::WriteFailed {
            stage: "online", ..
        } => WriteErrKind::Offline,
        ProtocolError::WriteFailed { stage, .. } => WriteErrKind::Failed(stage),
        ProtocolError::InvalidReply(msg) if msg.contains("offline") => WriteErrKind::Offline,
        ProtocolError::Hid(_) => WriteErrKind::Failed("hid"),
        ProtocolError::InvalidParam(_) => WriteErrKind::Failed("param"),
        ProtocolError::Unsupported(_) => WriteErrKind::Failed("unsupported"),
        ProtocolError::InvalidReply(_) => WriteErrKind::Failed("reply"),
    }
}

/// Runs completely off the UI thread inside a one-shot ephemeral worker thread, returning
/// fresh hardware readback (`DriverInfo`, `WriteCaps`) without disturbing battery cache state.
#[allow(clippy::too_many_arguments)]
fn execute_write_worker(
    device_key: &str,
    hid_path: Option<&str>,
    device_index: u8,
    vid_pid: (u16, u16),
    dev_conn: ConnectionMode,
    param: WriteParam,
    driver_hint: Option<DriverInfo>,
    vid_pids: &[(u16, u16)],
    custom_devices: &[CustomDevice],
) -> Result<(DriverInfo, WriteCaps), WriteErrKind> {
    let mut colls = enumerate_hid();
    colls.sort_by_key(|c| {
        resolve_device(c.vid, c.pid, custom_devices)
            .map(|r| collection_priority(c, &r.spec))
            .unwrap_or(1)
    });
    let Some((coll, spec)) = select_write_collection(
        &colls,
        custom_devices,
        device_key,
        hid_path,
        vid_pid,
        dev_conn,
        vid_pids,
    ) else {
        return Err(WriteErrKind::Offline);
    };

    let current_info = match driver_hint {
        Some(info) => info,
        None => read_driver_info(coll, &spec).map_err(|e| classify_write_error(&e))?,
    };

    match write_param_and_readback_slot(coll, &colls, &spec, device_index, &current_info, param) {
        Ok(fresh_info) => {
            let fresh_caps = write_capabilities(&spec, &fresh_info);
            Ok((fresh_info, fresh_caps))
        }
        Err(err) => Err(classify_write_error(&err)),
    }
}

/// Visual cache key for one tray notification icon slot.
type TrayVisualKey = (IconVisualState, i32, bool, Option<TrayDeviceBadge>);

/// State of one independent fixed-GUID Win32 notification-area slot (`0..MAX_TRAY_SLOTS`).
struct TrayIconSlot {
    slot_idx: usize,
    device_key: Option<String>,
    added: bool,
    use_guid: bool,
    hicon: Option<HICON>,
    last_visual: Option<TrayVisualKey>,
    last_tooltip: String,
}

impl TrayIconSlot {
    fn new(slot_idx: usize) -> Self {
        Self {
            slot_idx,
            device_key: None,
            added: false,
            use_guid: true,
            hicon: None,
            last_visual: None,
            last_tooltip: String::new(),
        }
    }
}

struct TrayApp {
    hwnd: HWND,
    taskbar_created_msg: u32,
    dev_notify: Option<HDEVNOTIFY>,
    cache_path: PathBuf,
    cache: BatteryCache,
    settings_path: PathBuf,
    settings: AppSettings,
    custom_devices: Vec<CustomDevice>,
    devices: Vec<TrackedDevice>,
    /// Remembers the last seen logical `key` (`addr_xxxxxx`) for a `(vid, pid)` so that if a
    /// wireless dongle later times out while the mouse sleeps, we still preserve its cached level.
    last_key_by_vid_pid: Vec<((u16, u16), String)>,
    /// Lightweight per-mouse cached `(DriverInfo, WriteCaps)` for 0ms Flyout opens before async probe finishes.
    last_drivers: Vec<(String, DriverInfo, WriteCaps)>,
    widget: Option<TaskbarWidget>,
    flyout_hwnd: Option<HWND>,
    flyout_focus_key: Option<String>,
    last_flyout_closed_key: Option<String>,
    flyout_gen: u64,
    probe_gen: u64,
    probe_in_flight: bool,
    last_flyout_closed_ms: u64,
    last_poll_hhmm: String,
    tray_slots: Vec<TrayIconSlot>,
}

/// Detailed diagnostic outcome of one `sync_tray_icon` call (used by `--tray-diag`).
#[derive(Clone, Debug)]
struct TraySyncReport {
    action: &'static str,
    cb_size: u32,
    icon_diag: Option<IconRenderResult>,
    hicon_raw: usize,
    guid_attempted: bool,
    guid_ok: bool,
    guid_err: u32,
    uid_attempted: bool,
    uid_ok: bool,
    uid_err: u32,
    final_ok: bool,
    active_mode: &'static str,
    tooltip: String,
}

impl TrayApp {
    fn new() -> Self {
        let cache_path = default_cache_path();
        let cache = BatteryCache::load_file(&cache_path);
        let settings_path = default_settings_path();
        let settings = AppSettings::load_file(&settings_path);
        let custom_devices = load_custom_devices_next_to_exe();
        Self {
            hwnd: HWND::default(),
            taskbar_created_msg: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            dev_notify: None,
            cache_path,
            cache,
            settings_path,
            settings,
            custom_devices,
            devices: Vec::new(),
            last_key_by_vid_pid: Vec::new(),
            last_drivers: Vec::new(),
            widget: None,
            flyout_hwnd: None,
            flyout_focus_key: None,
            last_flyout_closed_key: None,
            flyout_gen: 0,
            probe_gen: 0,
            probe_in_flight: false,
            last_flyout_closed_ms: 0,
            last_poll_hhmm: format_local_hhmm(),
            tray_slots: (0..MAX_TRAY_SLOTS).map(TrayIconSlot::new).collect(),
        }
    }

    fn cache_driver_snapshot(&mut self, key: &str, info: DriverInfo, caps: WriteCaps) {
        if let Some((_, d, c)) = self.last_drivers.iter_mut().find(|(k, _, _)| k == key) {
            *d = info;
            *c = caps;
        } else {
            self.last_drivers.push((key.to_string(), info, caps));
        }
    }

    fn lookup_cached_driver(&self, key: &str) -> Option<(&DriverInfo, &WriteCaps)> {
        self.last_drivers
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, d, c)| (d, c))
    }

    fn init_widget(&mut self) {
        if !self.hwnd.0.is_null() && self.widget.is_none() {
            self.widget = Some(TaskbarWidget::new(self.hwnd));
        }
    }

    fn any_tray_icon_added(&self) -> bool {
        self.tray_slots.iter().any(|s| s.added)
    }

    fn remove_tray_slot(&mut self, idx: usize) {
        let Some(slot) = self.tray_slots.get_mut(idx) else {
            return;
        };
        if slot.added {
            let nid = build_slot_notify_data(self.hwnd, slot, None, None);
            unsafe {
                let _ = shell_notify_icon(NIM_DELETE, &nid);
            }
            slot.added = false;
            slot.last_visual = None;
            slot.last_tooltip.clear();
            slot.device_key = None;
        }
        if let Some(icon) = slot.hicon.take() {
            unsafe {
                let _ = DestroyIcon(icon);
            }
        }
    }

    fn remove_all_tray_icons(&mut self) {
        for idx in 0..self.tray_slots.len() {
            self.remove_tray_slot(idx);
        }
    }

    fn sync_layout_timer(&self) {
        if self.hwnd.0.is_null() {
            return;
        }
        unsafe {
            if self.settings.display_mode == DisplayMode::TaskbarWidget {
                let _ = SetTimer(Some(self.hwnd), TIMER_LAYOUT_ID, LAYOUT_CHECK_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_LAYOUT_ID);
            }
        }
    }

    /// Synchronizes whichever display mode is active:
    /// - `TaskbarWidget`: mounts & paints `[🖱️ 86%]` (1 device) or dual-row micro-capsules (2+ devices)
    ///   in `Shell_TrayWnd` and hides duplicate tray icons; automatically falls back to tray icons if unavailable.
    /// - `TrayIconOnly`: destroys any taskbar widget and updates independent per-mouse fixed-GUID tray icons.
    fn sync_presentation(&mut self, force_readd: bool) -> Option<TraySyncReport> {
        let slots = build_widget_slots(
            &self.devices,
            self.settings.show_sleeping_in_taskbar,
            self.settings.language,
        );
        let default_tip = format_tooltip(&self.devices, self.settings.language);

        let widget_size = self.settings.widget_size;

        match self.settings.display_mode {
            DisplayMode::TaskbarWidget => {
                self.init_widget();
                let widget_ok = self
                    .widget
                    .as_mut()
                    .is_some_and(|w| w.sync_slots(&slots, widget_size, &default_tip, force_readd));
                if widget_ok {
                    // Hide duplicate tray icons while taskbar widget is active.
                    self.remove_all_tray_icons();
                    None
                } else {
                    // Smooth fallback to tray digit icon(s) if taskbar cannot be hosted.
                    self.sync_tray_icons(force_readd)
                }
            }
            DisplayMode::TrayIconOnly => {
                if let Some(w) = self.widget.as_mut() {
                    w.destroy();
                }
                self.sync_tray_icons(force_readd)
            }
        }
    }

    fn check_widget_layout(&mut self) {
        if self.settings.display_mode != DisplayMode::TaskbarWidget {
            return;
        }
        let slots = build_widget_slots(
            &self.devices,
            self.settings.show_sleeping_in_taskbar,
            self.settings.language,
        );
        let default_tip = format_tooltip(&self.devices, self.settings.language);
        let widget_size = self.settings.widget_size;
        self.init_widget();
        let ok = self
            .widget
            .as_mut()
            .is_some_and(|w| w.check_layout(&slots, widget_size, &default_tip));
        if ok {
            if self.any_tray_icon_added() {
                self.remove_all_tray_icons();
            }
        } else if !self.any_tray_icon_added() {
            let _ = self.sync_tray_icons(true);
        }
    }

    fn set_display_mode(&mut self, mode: DisplayMode) {
        if self.settings.display_mode == mode {
            return;
        }
        let open_fh = self.flyout_hwnd;
        if let Some(fh) = open_fh {
            set_flyout_mode_switch_guard(fh, true);
        }
        self.settings.display_mode = mode;
        let _ = self.settings.save_file(&self.settings_path);
        self.sync_layout_timer();
        let _ = self.sync_presentation(true);
        if let Some(fh) = open_fh {
            if mode == DisplayMode::TaskbarWidget {
                self.set_widget_tooltip_suppressed(true);
            }
            let new_anchor = self.flyout_anchor_rect(Some(0), mode == DisplayMode::TaskbarWidget);
            reanchor_and_focus_flyout(fh, new_anchor);
            set_flyout_mode_switch_guard(fh, false);
        }
    }

    fn current_flyout_prefs(&self) -> FlyoutPrefs {
        FlyoutPrefs {
            display_mode: self.settings.display_mode,
            widget_size: self.settings.widget_size,
            poll_interval_mins: normalize_poll_interval_mins(self.settings.poll_interval_mins),
            language: self.settings.language,
            show_sleeping: self.settings.show_sleeping_in_taskbar,
            autostart: is_autostart_enabled(),
        }
    }

    fn set_widget_size(&mut self, size: WidgetSize) {
        if self.settings.widget_size == size {
            return;
        }
        self.settings.widget_size = size;
        let _ = self.settings.save_file(&self.settings_path);
        let _ = self.sync_presentation(false);
    }

    fn toggle_show_sleeping_in_taskbar(&mut self) {
        self.settings.show_sleeping_in_taskbar = !self.settings.show_sleeping_in_taskbar;
        let _ = self.settings.save_file(&self.settings_path);
        let _ = self.sync_presentation(false);
    }

    fn set_poll_interval_mins(&mut self, mins: u32) {
        let mins = normalize_poll_interval_mins(mins);
        if self.settings.poll_interval_mins == mins {
            return;
        }
        self.settings.poll_interval_mins = mins;
        let _ = self.settings.save_file(&self.settings_path);
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = SetTimer(
                    Some(self.hwnd),
                    TIMER_POLL_ID,
                    self.settings.poll_interval_ms(),
                    None,
                );
            }
        }
    }

    fn set_language(&mut self, lang: Lang) {
        if self.settings.language == lang {
            return;
        }
        self.settings.language = lang;
        let _ = self.settings.save_file(&self.settings_path);
        let _ = self.sync_presentation(false);
        if let Some(fh) = self.flyout_hwnd {
            update_flyout_language(fh, lang);
        }
    }

    fn flyout_anchor_rect(&self, slot_idx: Option<usize>, from_widget: bool) -> RECT {
        if from_widget
            && self.settings.display_mode == DisplayMode::TaskbarWidget
            && let Some(rc) = self
                .widget
                .as_ref()
                .and_then(|w| w.slot_window_rect(slot_idx))
        {
            return rc;
        }
        let idx = slot_idx.unwrap_or(0);
        if let Some(slot) = self.tray_slots.get(idx)
            && slot.added
        {
            let ident = NOTIFYICONIDENTIFIER {
                cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
                hWnd: self.hwnd,
                uID: if slot.use_guid {
                    0
                } else {
                    FALLBACK_ICON_UID_BASE + slot.slot_idx as u32
                },
                guidItem: if slot.use_guid {
                    TRAY_ICON_GUIDS[slot.slot_idx]
                } else {
                    GUID::zeroed()
                },
            };
            if let Some(rc) = unsafe { shell_notify_icon_get_rect(&ident) }
                && rc.right > rc.left
                && rc.bottom > rc.top
            {
                return rc;
            }
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        RECT {
            left: pt.x - 12,
            top: pt.y - 12,
            right: pt.x + 12,
            bottom: pt.y + 12,
        }
    }

    /// Builds an instant 0ms snapshot of `FlyoutCard`s from in-memory `self.devices` and cached
    /// `(DriverInfo, WriteCaps)` with ZERO blocking HID I/O on the UI thread.
    fn build_flyout_cards_snapshot(
        &self,
        focus_device_key: Option<&str>,
        pending_async_probe: bool,
    ) -> Vec<FlyoutCard> {
        let mut cards = Vec::with_capacity(self.devices.len());
        for dev in &self.devices {
            let (driver, caps) = if dev.online {
                self.lookup_cached_driver(&dev.key)
                    .map(|(d, c)| (Some(d.clone()), c.clone()))
                    .unwrap_or_else(|| (None, WriteCaps::default()))
            } else {
                (None, WriteCaps::default())
            };
            let loading_driver = dev.online && driver.is_none() && pending_async_probe;
            cards.push(FlyoutCard {
                device_key: dev.key.clone(),
                hid_path: dev.hid_path.clone(),
                device_index: dev.device_index,
                vid_pid: dev.vid_pid,
                name: dev.name.clone(),
                percent: dev.percent,
                voltage_mv: dev.voltage_mv,
                charging: dev.charging,
                online: dev.online,
                loading_driver,
                connection: dev.connection,
                protocol: dev.protocol,
                driver,
                caps,
            });
        }

        // Deterministic ordering: focused mouse first (if clicked), then online before sleeping.
        cards.sort_by(|a, b| {
            let a_focus = focus_device_key.is_some_and(|k| k == a.device_key);
            let b_focus = focus_device_key.is_some_and(|k| k == b.device_key);
            (!a_focus)
                .cmp(&!b_focus)
                .then_with(|| (!a.online).cmp(&!b.online))
                .then_with(|| a.device_key.cmp(&b.device_key))
        });
        cards
    }

    /// Spawns a one-shot ephemeral worker thread (`bh-probe`) to run non-waking online/battery
    /// checks across all receivers (including sleeping devices to detect newly awakened mice),
    /// and optionally fetches `read_driver_info()` ONLY for mice that are awake.
    fn spawn_async_probe(
        &mut self,
        fetch_drivers: bool,
        reload_custom: bool,
        force_reset_flyout: bool,
    ) {
        if self.hwnd.0.is_null() {
            return;
        }
        if reload_custom {
            self.custom_devices = load_custom_devices_next_to_exe();
        }
        if self.probe_in_flight && !force_reset_flyout && !fetch_drivers {
            return;
        }
        self.probe_gen = self.probe_gen.wrapping_add(1);
        let probe_gen = self.probe_gen;
        let flyout_gen = self.flyout_gen;
        let owner_raw = self.hwnd.0 as isize;
        let custom_devices = self.custom_devices.clone();
        self.probe_in_flight = true;

        let spawned = std::thread::Builder::new()
            .name("bh-probe".into())
            .spawn(move || {
                let batch = poll_endpoints_blocking(&custom_devices, fetch_drivers);
                let payload = Box::into_raw(Box::new(AsyncProbeResult {
                    probe_gen,
                    flyout_gen,
                    force_reset_flyout,
                    batch,
                }));
                let post_ok = unsafe {
                    PostMessageW(
                        Some(HWND(owner_raw as *mut c_void)),
                        WM_ASYNC_PROBE_DONE,
                        WPARAM(0),
                        LPARAM(payload as isize),
                    )
                    .is_ok()
                };
                if !post_ok {
                    unsafe {
                        drop(Box::from_raw(payload));
                    }
                }
            });
        if spawned.is_err() {
            self.probe_in_flight = false;
        }
    }

    fn set_widget_tooltip_suppressed(&mut self, suppress: bool) {
        let hover_cleared = self
            .widget
            .as_mut()
            .is_some_and(|w| w.set_tooltip_suppressed(suppress));
        if hover_cleared && self.settings.display_mode == DisplayMode::TaskbarWidget {
            let slots = build_widget_slots(
                &self.devices,
                self.settings.show_sleeping_in_taskbar,
                self.settings.language,
            );
            let default_tip = format_tooltip(&self.devices, self.settings.language);
            let widget_size = self.settings.widget_size;
            if let Some(w) = self.widget.as_mut() {
                let _ = w.sync_slots(&slots, widget_size, &default_tip, false);
            }
        }
    }

    fn toggle_flyout_for(
        &mut self,
        focus_key: Option<&str>,
        slot_idx: Option<usize>,
        from_widget: bool,
    ) {
        if let Some(fh) = self.flyout_hwnd.take() {
            let same_focus = self.flyout_focus_key.as_deref() == focus_key;
            self.last_flyout_closed_key = self.flyout_focus_key.take();
            close_flyout(fh);
            self.last_flyout_closed_ms = unsafe { GetTickCount64() };
            if same_focus || focus_key.is_none() {
                self.set_widget_tooltip_suppressed(false);
                return;
            }
            // User clicked a different mouse slot while Flyout was open: immediately re-open
            // focused on the newly clicked mouse.
        } else {
            let now_ms = unsafe { GetTickCount64() };
            let clicking_same_slot = focus_key.is_none()
                || self.last_flyout_closed_key.is_none()
                || self.last_flyout_closed_key.as_deref() == focus_key;
            if clicking_same_slot && should_suppress_reopen(now_ms, self.last_flyout_closed_ms) {
                self.set_widget_tooltip_suppressed(false);
                return;
            }
        }
        // Suppress tooltip & clear hover lift before opening Flyout.
        self.set_widget_tooltip_suppressed(true);
        // 0ms instant open using current in-memory state + cached driver snapshots, then run a
        // one-shot background wake-check across all receivers (detecting any just-awakened mouse).
        let cards = self.build_flyout_cards_snapshot(focus_key, true);
        let anchor = self.flyout_anchor_rect(slot_idx, from_widget);
        self.flyout_gen = self.flyout_gen.wrapping_add(1);
        self.flyout_focus_key = focus_key.map(str::to_string);
        self.flyout_hwnd = open_flyout(
            self.hwnd,
            anchor,
            cards,
            self.last_poll_hhmm.clone(),
            self.settings.language,
            FlyoutView::Devices,
            self.current_flyout_prefs(),
        );
        if self.flyout_hwnd.is_none() {
            self.set_widget_tooltip_suppressed(false);
        }
        self.spawn_async_probe(true, false, false);
    }

    /// Opens the Flyout directly in its built-in Settings view (triggered from the right-click menu).
    fn open_settings_flyout(&mut self) {
        let prefs = self.current_flyout_prefs();
        if let Some(fh) = self.flyout_hwnd {
            update_flyout_prefs(fh, prefs);
            switch_flyout_view(fh, FlyoutView::Settings);
            return;
        }
        self.set_widget_tooltip_suppressed(true);
        let cards = self.build_flyout_cards_snapshot(None, true);
        let from_widget = self.settings.display_mode == DisplayMode::TaskbarWidget;
        let anchor = self.flyout_anchor_rect(Some(0), from_widget);
        self.flyout_gen = self.flyout_gen.wrapping_add(1);
        self.flyout_focus_key = None;
        self.flyout_hwnd = open_flyout(
            self.hwnd,
            anchor,
            cards,
            self.last_poll_hhmm.clone(),
            self.settings.language,
            FlyoutView::Settings,
            prefs,
        );
        if self.flyout_hwnd.is_none() {
            self.set_widget_tooltip_suppressed(false);
        }
        self.spawn_async_probe(true, false, false);
    }

    /// Applies preference changes clicked inside the Flyout's built-in Settings view immediately
    /// without closing the Flyout (allowing live preview of taskbar widget modes and sizes).
    fn handle_flyout_pref_change(&mut self, flyout_hint: Option<HWND>) {
        let Some(fh) = self.flyout_hwnd.or(flyout_hint) else {
            return;
        };
        if self.flyout_hwnd.is_none() {
            self.flyout_hwnd = Some(fh);
        }
        let actions = take_pending_prefs(fh);
        if actions.is_empty() {
            return;
        }
        for act in actions {
            match act {
                PrefAction::DisplayMode(mode) => self.set_display_mode(mode),
                PrefAction::WidgetSize(size) => self.set_widget_size(size),
                PrefAction::PollInterval(mins) => self.set_poll_interval_mins(mins),
                PrefAction::Language(lang) => self.set_language(lang),
                PrefAction::ToggleShowSleeping => self.toggle_show_sleeping_in_taskbar(),
                PrefAction::ToggleAutostart => {
                    let _ = set_autostart_enabled(!is_autostart_enabled());
                }
            }
        }
        if let Some(active_fh) = self.flyout_hwnd {
            update_flyout_prefs(active_fh, self.current_flyout_prefs());
        }
    }

    fn refresh_open_flyout(&mut self) {
        self.spawn_async_probe(true, true, true);
    }

    /// Offloads a verified hardware parameter write + live readback to a one-shot ephemeral worker
    /// thread (`std::thread::Builder::spawn`), keeping the Win32 UI thread 100% responsive and
    /// leaving zero background threads or heap residency once the write completes.
    fn handle_flyout_write(&mut self, flyout_hint: Option<HWND>) {
        let Some(fh) = self.flyout_hwnd.or(flyout_hint) else {
            return;
        };
        if self.flyout_hwnd.is_none() {
            self.flyout_hwnd = Some(fh);
        }
        let Some(req) = take_pending_write(fh) else {
            return;
        };
        let tracked = self.devices.iter().find(|d| d.key == req.device_key);
        if tracked.is_some_and(|d| !d.online) {
            apply_card_write_result(fh, &req.device_key, Err(WriteErrKind::Offline));
            return;
        }
        let dev_conn = tracked.map(|d| d.connection).unwrap_or(req.connection);
        let hid_path = req
            .hid_path
            .or_else(|| tracked.and_then(|d| d.hid_path.clone()));
        let vid_pid = if req.vid_pid != (0, 0) {
            req.vid_pid
        } else {
            tracked.map(|d| d.vid_pid).unwrap_or((0, 0))
        };

        let owner_raw = self.hwnd.0 as isize;
        let flyout_raw = fh.0 as isize;
        let flyout_gen = self.flyout_gen;
        let vid_pids: Vec<(u16, u16)> = self
            .last_key_by_vid_pid
            .iter()
            .filter_map(|(vp, k)| {
                if k == &req.device_key {
                    Some(*vp)
                } else {
                    None
                }
            })
            .collect();
        let custom_devices = self.custom_devices.clone();
        let device_index = req.device_index;
        let device_key = req.device_key;
        let device_key_fallback = device_key.clone();
        let param = req.param;
        let driver_hint = req.driver_hint;

        let spawned = std::thread::Builder::new()
            .name("bh-write".into())
            .spawn(move || {
                let result = execute_write_worker(
                    &device_key,
                    hid_path.as_deref(),
                    device_index,
                    vid_pid,
                    dev_conn,
                    param,
                    driver_hint,
                    &vid_pids,
                    &custom_devices,
                );
                let payload = Box::into_raw(Box::new(AsyncWriteResult {
                    flyout_gen,
                    flyout_hwnd_raw: flyout_raw,
                    device_key,
                    result,
                }));
                let post_ok = unsafe {
                    PostMessageW(
                        Some(HWND(owner_raw as *mut c_void)),
                        WM_FLYOUT_WRITE_DONE,
                        WPARAM(0),
                        LPARAM(payload as isize),
                    )
                    .is_ok()
                };
                if !post_ok {
                    // Tray window already destroyed: immediately free payload (zero leak).
                    unsafe {
                        drop(Box::from_raw(payload));
                    }
                }
            });

        if spawned.is_err() {
            apply_card_write_result(
                fh,
                &device_key_fallback,
                Err(WriteErrKind::Failed("thread")),
            );
        }
    }

    fn widget_diag(&self) -> Option<WidgetDiag> {
        self.widget.as_ref().and_then(|w| w.last_diag.clone())
    }

    fn remember_vid_pid_key(&mut self, vid: u16, pid: u16, key: &str) {
        if let Some((_, existing)) = self
            .last_key_by_vid_pid
            .iter_mut()
            .find(|((v, p), _)| *v == vid && *p == pid)
        {
            existing.clear();
            existing.push_str(key);
        } else {
            self.last_key_by_vid_pid.push(((vid, pid), key.to_string()));
        }
    }

    fn lookup_remembered_key(&self, vid: u16, pid: u16) -> Option<&str> {
        self.last_key_by_vid_pid
            .iter()
            .find(|((v, p), _)| *v == vid && *p == pid)
            .map(|(_, k)| k.as_str())
    }

    /// Synchronizes up to `MAX_TRAY_SLOTS` independent fixed-GUID tray icons (1 per displayed mouse),
    /// immediately deleting (`NIM_DELETE`) & freeing (`DestroyIcon`) any removed/hidden slots.
    fn sync_tray_icons(&mut self, force_readd: bool) -> Option<TraySyncReport> {
        if self.hwnd.0.is_null() {
            return None;
        }
        let size = query_tray_icon_size();
        let light = is_taskbar_light_theme();
        let lang = self.settings.language;

        let displayed =
            select_displayed_devices(&self.devices, self.settings.show_sleeping_in_taskbar);
        let multi = displayed.len() >= 2;

        struct DesiredSlot {
            device_key: Option<String>,
            visual: IconVisualState,
            badge: Option<TrayDeviceBadge>,
            tooltip: String,
        }

        let mut desired: Vec<DesiredSlot> = Vec::new();
        if displayed.is_empty() {
            desired.push(DesiredSlot {
                device_key: None,
                visual: IconVisualState {
                    percent: None,
                    charging: false,
                    sleeping: false,
                },
                badge: None,
                tooltip: format_tooltip(&self.devices, lang),
            });
        } else if !multi {
            let d = displayed[0];
            desired.push(DesiredSlot {
                device_key: Some(d.key.clone()),
                visual: device_visual_state(d),
                badge: None,
                tooltip: format_tooltip(&self.devices, lang),
            });
        } else {
            let mut brand_counts = [0usize; Brand::COUNT];
            for d in displayed.into_iter().take(MAX_TRAY_SLOTS) {
                let b_idx = d.brand.index();
                let occ = brand_counts[b_idx];
                brand_counts[b_idx] += 1;
                desired.push(DesiredSlot {
                    device_key: Some(d.key.clone()),
                    visual: device_visual_state(d),
                    badge: Some(TrayDeviceBadge {
                        tag: tray_device_tag(&d.name, d.custom_short_name.as_deref()),
                        accent: brand_accent_color(d.brand, occ, light),
                    }),
                    tooltip: format_single_device_tooltip(d, lang),
                });
            }
        }

        // Immediately remove & destroy any surplus tray icon slots when mice unplug or hide.
        for idx in desired.len()..self.tray_slots.len() {
            self.remove_tray_slot(idx);
        }

        let mut primary_report: Option<TraySyncReport> = None;
        for (idx, target) in desired.into_iter().enumerate() {
            let rep = sync_one_tray_slot(
                self.hwnd,
                &mut self.tray_slots[idx],
                target.device_key,
                target.visual,
                target.badge,
                &target.tooltip,
                size,
                light,
                force_readd,
            );
            if idx == 0 {
                primary_report = rep;
            }
        }
        primary_report
    }

    /// Polls all connected whitelisted + custom wireless mice using ONLY lightweight `read_battery()`.
    /// When `respect_idle_guard` is true (10-minute background timer), skips HID completely if the
    /// system has been idle >= 3 minutes so sleeping mice are never woken.
    fn poll_batteries(
        &mut self,
        respect_idle_guard: bool,
        reload_custom: bool,
    ) -> Option<TraySyncReport> {
        if respect_idle_guard
            && let Some(idle_ms) = query_system_idle_ms()
            && should_skip_poll_for_idle(idle_ms)
        {
            return None;
        }
        if reload_custom {
            self.custom_devices = load_custom_devices_next_to_exe();
        }
        let batch = poll_endpoints_blocking(&self.custom_devices, false);
        self.apply_polled_endpoints(batch)
    }

    /// Applies polled endpoint results (from either synchronous `poll_batteries` or asynchronous
    /// wake-check `WM_ASYNC_PROBE_DONE`): resolves canonical keys, smooths battery levels, updates
    /// exact `hid_path` bindings & cached `DriverInfo`, saves cache, and redraws taskbar/tray UI.
    fn apply_polled_endpoints(&mut self, batch: PollBatch) -> Option<TraySyncReport> {
        let PollBatch {
            mut raw_reads,
            present_paths,
        } = batch;
        let now = now_unix_secs();

        // Collect all known wireless sibling keys (from this poll's wireless endpoints + previous
        // tracked memory) so wired endpoints without an RF address inherit their sibling's key.
        let mut sibling_keys: Vec<(String, Brand, ProtocolKind, ConnectionMode, bool)> = Vec::new();
        for ep in &raw_reads {
            if ep.spec.connection != ConnectionMode::Wireless {
                continue;
            }
            let (addr, online) = match &ep.battery {
                Ok(bat) => (bat.device_addr, bat.online),
                Err(_) => (None, false),
            };
            let k = if let Some(ref ov) = ep.canonical_key_override {
                ov.clone()
            } else if let Some([a0, a1, a2]) = addr
                && (a0 != 0 || a1 != 0 || a2 != 0)
            {
                format!("addr_{a0:02x}{a1:02x}{a2:02x}")
            } else if let Some(rem) = self.lookup_remembered_key(ep.vid, ep.pid) {
                rem.to_string()
            } else {
                make_device_key(None, ep.vid, ep.pid)
            };
            sibling_keys.push((
                k,
                ep.spec.brand,
                ep.spec.protocol,
                ep.spec.connection,
                online,
            ));
        }
        for prev_dev in &self.devices {
            if prev_dev.connection == ConnectionMode::Wireless
                && !sibling_keys.iter().any(|(k, ..)| k == &prev_dev.key)
            {
                sibling_keys.push((
                    prev_dev.key.clone(),
                    prev_dev.brand,
                    prev_dev.protocol,
                    prev_dev.connection,
                    false,
                ));
            }
        }
        let sibling_refs: Vec<SiblingEndpoint<'_>> = sibling_keys
            .iter()
            .map(|(k, brand, protocol, connection, online)| SiblingEndpoint {
                key: k.as_str(),
                brand: *brand,
                protocol: *protocol,
                connection: *connection,
                online: *online,
            })
            .collect();

        // Process non-charging readings before charging readings within the same poll pass so
        // simultaneous wireless + wired hot-plug snapshots always preserve the charging state last.
        raw_reads.sort_by_key(|r| matches!(r.battery, Ok(ref b) if b.charging == Some(true)));

        // Phase 2: resolve canonical keys (wired & wireless unified), smooth via `battery_state`,
        // persist cache, and merge endpoints of the same physical mouse.
        let mut next_devices: Vec<TrackedDevice> = Vec::new();
        let mut cache_dirty = false;

        for ep in raw_reads {
            let RawPolledEndpoint {
                vid,
                pid,
                hid_path,
                device_index,
                canonical_key_override,
                dynamic_name,
                spec,
                resolved_name,
                custom_short,
                is_custom,
                battery: read_res,
                driver,
            } = ep;
            let remembered = self.lookup_remembered_key(vid, pid).map(str::to_string);
            match read_res {
                Ok(bat) if bat.online => {
                    let key = canonical_key_override.unwrap_or_else(|| {
                        resolve_canonical_key(
                            bat.device_addr,
                            vid,
                            pid,
                            spec.brand,
                            spec.protocol,
                            spec.connection,
                            remembered.as_deref(),
                            &sibling_refs,
                            &self.cache,
                        )
                    });
                    if device_index == 0xFF {
                        self.remember_vid_pid_key(vid, pid, &key);
                    }

                    let charging = bat.charging.unwrap_or(false);
                    let target = resolve_target_percent(
                        spec.protocol,
                        bat.percent,
                        bat.voltage_percent,
                        charging,
                    );

                    let driver_model = driver.as_ref().and_then(|(d, _)| d.detected_model);
                    let detected_model = driver_model.or(bat.detected_model);

                    let prev_cached = self.cache.get(&key).cloned();
                    let display_name = if is_custom {
                        resolved_name.clone()
                    } else if let Some(ref dyn_name) = dynamic_name {
                        dyn_name.clone()
                    } else if let Some(model) = detected_model {
                        model.to_string()
                    } else if let Some(cached_name) =
                        prev_cached.as_ref().and_then(|c| c.name.as_deref())
                    {
                        cached_name.to_string()
                    } else {
                        resolved_name.clone()
                    };

                    let display_pct = target
                        .map(|t| {
                            let (lvl, lvl_ts) = smooth_battery_level(
                                prev_cached.as_ref(),
                                t,
                                bat.percent,
                                charging,
                                now,
                            );
                            let persist_name = if is_custom {
                                Some(resolved_name.as_str())
                            } else if let Some(ref dyn_name) = dynamic_name {
                                Some(dyn_name.as_str())
                            } else {
                                detected_model
                            };
                            self.cache
                                .upsert(&key, lvl, lvl_ts, now, persist_name, charging);
                            cache_dirty = true;
                            lvl
                        })
                        .or_else(|| prev_cached.as_ref().map(|c| c.level));

                    if let Some((info, caps)) = driver {
                        self.cache_driver_snapshot(&key, info, caps);
                    }

                    merge_tracked_device(
                        &mut next_devices,
                        TrackedDevice {
                            key,
                            hid_path: Some(hid_path),
                            device_index,
                            vid_pid: (vid, pid),
                            name: display_name,
                            custom_short_name: custom_short,
                            is_custom_name: is_custom,
                            percent: display_pct,
                            voltage_mv: bat.voltage_mv,
                            charging,
                            online: true,
                            sleeping: false,
                            connection: spec.connection,
                            brand: spec.brand,
                            protocol: spec.protocol,
                        },
                    );
                }
                Ok(bat) => {
                    // Mouse asleep or unlinked behind active receiver -> preserve last cached level!
                    let key = canonical_key_override.unwrap_or_else(|| {
                        resolve_canonical_key(
                            bat.device_addr,
                            vid,
                            pid,
                            spec.brand,
                            spec.protocol,
                            spec.connection,
                            remembered.as_deref(),
                            &sibling_refs,
                            &self.cache,
                        )
                    });
                    if device_index == 0xFF && bat.device_addr.is_some() {
                        self.remember_vid_pid_key(vid, pid, &key);
                    }
                    let cached = self.cache.get(&key);
                    let prev_mem = self.devices.iter().find(|d| d.key == key);
                    let pct = prev_mem
                        .and_then(|d| d.percent)
                        .or_else(|| cached.map(|c| c.level));
                    let name = if is_custom {
                        resolved_name.clone()
                    } else if let Some(ref dyn_name) = dynamic_name {
                        dyn_name.clone()
                    } else if let Some(model) = bat.detected_model {
                        model.to_string()
                    } else if let Some(prev) = prev_mem {
                        prev.name.clone()
                    } else if let Some(c_name) = cached.and_then(|c| c.name.as_deref()) {
                        c_name.to_string()
                    } else {
                        resolved_name.clone()
                    };

                    merge_tracked_device(
                        &mut next_devices,
                        TrackedDevice {
                            key,
                            hid_path: Some(hid_path),
                            device_index,
                            vid_pid: (vid, pid),
                            name,
                            custom_short_name: custom_short,
                            is_custom_name: is_custom,
                            percent: pct,
                            voltage_mv: None,
                            charging: false,
                            online: false,
                            sleeping: true,
                            connection: spec.connection,
                            brand: spec.brand,
                            protocol: spec.protocol,
                        },
                    );
                }
                Err(_) => {
                    // Transient timeout / sleeping mouse -> keep last known cached level, never zero out.
                    let key = canonical_key_override.unwrap_or_else(|| {
                        resolve_canonical_key(
                            None,
                            vid,
                            pid,
                            spec.brand,
                            spec.protocol,
                            spec.connection,
                            remembered.as_deref(),
                            &sibling_refs,
                            &self.cache,
                        )
                    });
                    let cached = self.cache.get(&key);
                    let prev_mem = self.devices.iter().find(|d| d.key == key);
                    let pct = prev_mem
                        .and_then(|d| d.percent)
                        .or_else(|| cached.map(|c| c.level));
                    let name = if is_custom {
                        resolved_name.clone()
                    } else if let Some(ref dyn_name) = dynamic_name {
                        dyn_name.clone()
                    } else if let Some(prev) = prev_mem {
                        prev.name.clone()
                    } else if let Some(c_name) = cached.and_then(|c| c.name.as_deref()) {
                        c_name.to_string()
                    } else {
                        resolved_name.clone()
                    };

                    merge_tracked_device(
                        &mut next_devices,
                        TrackedDevice {
                            key,
                            hid_path: Some(hid_path),
                            device_index,
                            vid_pid: (vid, pid),
                            name,
                            custom_short_name: custom_short,
                            is_custom_name: is_custom,
                            percent: pct,
                            voltage_mv: None,
                            charging: false,
                            online: false,
                            sleeping: true,
                            connection: spec.connection,
                            brand: spec.brand,
                            protocol: spec.protocol,
                        },
                    );
                }
            }
        }

        // Multi-slot Logitech sleep preservation: if a receiver is still physically plugged in
        // (`present_paths` contains its HID path), never erase a previously seen sleeping mouse
        // slot that missed this poll cycle — keep it visible as sleeping with cached battery.
        for prev in &self.devices {
            if prev.protocol == ProtocolKind::Logitech
                && let Some(ref p) = prev.hid_path
                && present_paths.iter().any(|cur| cur.eq_ignore_ascii_case(p))
                && !next_devices.iter().any(|d| d.key == prev.key)
            {
                let mut sleeping_copy = prev.clone();
                sleeping_copy.online = false;
                sleeping_copy.sleeping = true;
                sleeping_copy.charging = false;
                sleeping_copy.voltage_mv = None;
                next_devices.push(sleeping_copy);
            }
        }

        if cache_dirty {
            let _ = self.cache.save_file(&self.cache_path);
        }
        self.devices = next_devices;
        self.last_poll_hhmm = format_local_hhmm();
        self.sync_presentation(false)
    }

    fn show_context_menu(&mut self) {
        // Immediately pop & disable taskbar widget tooltip and clear hover before menu opens so
        // the tooltip can never pop over and obscure bottom items like "Exit".
        self.set_widget_tooltip_suppressed(true);
        if let Some(fh) = self.flyout_hwnd.take() {
            self.last_flyout_closed_key = self.flyout_focus_key.take();
            close_flyout(fh);
            self.last_flyout_closed_ms = unsafe { GetTickCount64() };
        }
        // Lightweight off-thread wake check when opening the right-click menu (0ms menu latency).
        self.spawn_async_probe(false, false, false);
        let lang = self.settings.language;
        let tr = i18n::strings(lang);
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                self.set_widget_tooltip_suppressed(false);
                return;
            };
            let append_item = |menu, flags, id: usize, text: &str| {
                let wide = i18n::to_wide_null(text);
                let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
            };

            // Minimal single-level 3-item menu (zero cascading `>` submenus):
            // 1. Refresh Now  2. Preferences (opens Flyout Settings view)  3. Exit
            append_item(hmenu, MF_STRING, IDM_REFRESH, tr.menu_refresh);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
            append_item(hmenu, MF_STRING, IDM_PREFERENCES, tr.menu_preferences);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
            append_item(hmenu, MF_STRING, IDM_EXIT, tr.menu_exit);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(
                hmenu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                Some(0),
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);
        }
        if self.flyout_hwnd.is_none() {
            self.set_widget_tooltip_suppressed(false);
        }
    }

    fn schedule_debounced_refresh(&self) {
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_DEBOUNCE_ID, DEVICE_DEBOUNCE_MS, None);
        }
    }

    fn cleanup(&mut self) {
        if let Some(fh) = self.flyout_hwnd.take() {
            close_flyout(fh);
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_POLL_ID);
            let _ = KillTimer(Some(self.hwnd), TIMER_DEBOUNCE_ID);
            let _ = KillTimer(Some(self.hwnd), TIMER_LAYOUT_ID);
            if let Some(notify) = self.dev_notify.take() {
                let _ = UnregisterDeviceNotification(notify);
            }
        }
        if let Some(w) = self.widget.as_mut() {
            w.destroy();
        }
        self.remove_all_tray_icons();
    }
}

fn build_slot_notify_data(
    hwnd: HWND,
    slot: &TrayIconSlot,
    icon: Option<HICON>,
    tooltip: Option<&str>,
) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: if slot.use_guid {
            0
        } else {
            FALLBACK_ICON_UID_BASE + slot.slot_idx as u32
        },
        uCallbackMessage: WM_TRAY_ICON_BASE + slot.slot_idx as u32,
        dwState: NOTIFY_ICON_STATE(0),
        dwStateMask: NOTIFY_ICON_STATE(0),
        guidItem: if slot.use_guid {
            TRAY_ICON_GUIDS[slot.slot_idx]
        } else {
            GUID::zeroed()
        },
        ..Default::default()
    };
    let mut flags = NIF_MESSAGE;
    if slot.use_guid {
        flags |= NIF_GUID;
    }
    if let Some(hicon) = icon {
        nid.hIcon = hicon;
        flags |= NIF_ICON;
    }
    if let Some(tip) = tooltip {
        let units: Vec<u16> = tip.encode_utf16().take(127).collect();
        nid.szTip[..units.len()].copy_from_slice(&units);
        nid.szTip[units.len()] = 0;
        flags |= NIF_TIP;
    }
    nid.uFlags = flags;
    nid
}

fn try_add_slot_icon(
    hwnd: HWND,
    slot: &mut TrayIconSlot,
    icon_handle: HICON,
    tooltip: &str,
    report: &mut TraySyncReport,
) -> bool {
    if slot.use_guid {
        report.guid_attempted = true;
        let nid_guid = build_slot_notify_data(hwnd, slot, Some(icon_handle), Some(tooltip));
        let (ok1, err1) = unsafe {
            SetLastError(NO_ERROR);
            let ok = shell_notify_icon(NIM_ADD, &nid_guid).as_bool();
            let err = GetLastError().0;
            (ok, err)
        };
        if ok1 {
            report.guid_ok = true;
            report.guid_err = 0;
            report.active_mode = "NIF_GUID";
            return true;
        }
        let (ok2, err2) = unsafe {
            let _ = shell_notify_icon(NIM_DELETE, &nid_guid);
            SetLastError(NO_ERROR);
            let ok = shell_notify_icon(NIM_ADD, &nid_guid).as_bool();
            let err = GetLastError().0;
            (ok, err)
        };
        if ok2 {
            report.guid_ok = true;
            report.guid_err = 0;
            report.active_mode = "NIF_GUID (cleared stale slot)";
            return true;
        }
        report.guid_ok = false;
        report.guid_err = if err2 != 0 { err2 } else { err1 };
        slot.use_guid = false;
    }

    report.uid_attempted = true;
    let nid_uid = build_slot_notify_data(hwnd, slot, Some(icon_handle), Some(tooltip));
    let (ok_uid1, err_uid1) = unsafe {
        SetLastError(NO_ERROR);
        let ok = shell_notify_icon(NIM_ADD, &nid_uid).as_bool();
        let err = GetLastError().0;
        (ok, err)
    };
    if ok_uid1 {
        report.uid_ok = true;
        report.uid_err = 0;
        report.active_mode = "hWnd + uID (fallback)";
        return true;
    }
    let (ok_uid2, err_uid2) = unsafe {
        let _ = shell_notify_icon(NIM_DELETE, &nid_uid);
        SetLastError(NO_ERROR);
        let ok = shell_notify_icon(NIM_ADD, &nid_uid).as_bool();
        let err = GetLastError().0;
        (ok, err)
    };
    report.uid_ok = ok_uid2;
    report.uid_err = if ok_uid2 {
        0
    } else if err_uid2 != 0 {
        err_uid2
    } else {
        err_uid1
    };
    report.active_mode = if ok_uid2 {
        "hWnd + uID (fallback, cleared stale)"
    } else {
        "FAILED"
    };
    ok_uid2
}

#[allow(clippy::too_many_arguments)]
fn sync_one_tray_slot(
    hwnd: HWND,
    slot: &mut TrayIconSlot,
    device_key: Option<String>,
    visual: IconVisualState,
    badge: Option<TrayDeviceBadge>,
    tooltip: &str,
    size: i32,
    light: bool,
    force_readd: bool,
) -> Option<TraySyncReport> {
    slot.device_key = device_key;
    let visual_key: TrayVisualKey = (visual, size, light, badge);
    let need_new_icon = slot.hicon.is_none() || slot.last_visual != Some(visual_key);
    let need_update = force_readd || !slot.added || need_new_icon || slot.last_tooltip != tooltip;
    if !need_update {
        return None;
    }

    let icon_diag = if need_new_icon {
        Some(render_tray_icon_with_badge(size, visual, light, badge))
    } else {
        None
    };
    let new_icon = icon_diag.and_then(|d| d.hicon);
    let active_icon = new_icon.or(slot.hicon);

    let mut report = TraySyncReport {
        action: if !slot.added || force_readd {
            "NIM_ADD"
        } else {
            "NIM_MODIFY"
        },
        cb_size: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        icon_diag,
        hicon_raw: active_icon.map(|h| h.0 as usize).unwrap_or(0),
        guid_attempted: false,
        guid_ok: false,
        guid_err: 0,
        uid_attempted: false,
        uid_ok: false,
        uid_err: 0,
        final_ok: false,
        active_mode: if slot.use_guid {
            "NIF_GUID"
        } else {
            "hWnd + uID (fallback)"
        },
        tooltip: tooltip.to_string(),
    };

    let Some(icon_handle) = active_icon else {
        report.active_mode = "NO_HICON";
        return Some(report);
    };

    let ok = if !slot.added || force_readd {
        try_add_slot_icon(hwnd, slot, icon_handle, tooltip, &mut report)
    } else {
        let nid = build_slot_notify_data(hwnd, slot, Some(icon_handle), Some(tooltip));
        let mod_ok = unsafe {
            SetLastError(NO_ERROR);
            shell_notify_icon(NIM_MODIFY, &nid).as_bool()
        };
        if mod_ok {
            true
        } else {
            report.action = "NIM_MODIFY->NIM_ADD";
            try_add_slot_icon(hwnd, slot, icon_handle, tooltip, &mut report)
        }
    };

    report.final_ok = ok;
    if ok {
        slot.added = true;
        slot.last_visual = Some(visual_key);
        slot.last_tooltip.clear();
        slot.last_tooltip.push_str(tooltip);
    }

    if let Some(fresh) = new_icon
        && let Some(old) = slot.hicon.replace(fresh)
    {
        unsafe {
            let _ = DestroyIcon(old);
        }
    }

    Some(report)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe {
            &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayApp };
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let app = unsafe { &mut *ptr };

    if app.taskbar_created_msg != 0 && msg == app.taskbar_created_msg {
        for slot in &mut app.tray_slots {
            slot.added = false;
        }
        if let Some(w) = app.widget.as_mut() {
            w.destroy();
        }
        let _ = app.sync_presentation(true);
        return LRESULT(0);
    }

    if msg >= WM_TRAY_ICON_BASE && msg < WM_TRAY_ICON_BASE + MAX_TRAY_SLOTS as u32 {
        let slot_idx = (msg - WM_TRAY_ICON_BASE) as usize;
        let mouse_msg = (lparam.0 as u32) & 0xFFFF;
        if mouse_msg == WM_LBUTTONUP {
            let focus_key = app
                .tray_slots
                .get(slot_idx)
                .and_then(|s| s.device_key.clone());
            app.toggle_flyout_for(focus_key.as_deref(), Some(slot_idx), false);
        } else if mouse_msg == WM_RBUTTONUP || mouse_msg == WM_CONTEXTMENU {
            app.show_context_menu();
        }
        return LRESULT(0);
    }

    match msg {
        WM_WIDGET_CLICK => {
            let click_x = lparam.0 as i32;
            let (slot_idx, focus_key) = app
                .widget
                .as_ref()
                .map(|w| {
                    let idx = w.hit_test_slot(click_x);
                    let key = idx.and_then(|i| w.slot_device_key(i)).map(str::to_string);
                    (idx, key)
                })
                .unwrap_or((None, None));
            app.toggle_flyout_for(focus_key.as_deref(), slot_idx, true);
            LRESULT(0)
        }
        WM_FLYOUT_REFRESH => {
            app.refresh_open_flyout();
            LRESULT(0)
        }
        WM_FLYOUT_TOGGLE_LANG => {
            app.set_language(app.settings.language.toggle());
            LRESULT(0)
        }
        WM_FLYOUT_PREF_CHANGE => {
            let hint = if wparam.0 != 0 {
                Some(HWND(wparam.0 as *mut c_void))
            } else {
                None
            };
            app.handle_flyout_pref_change(hint);
            LRESULT(0)
        }
        WM_FLYOUT_WRITE => {
            let hint = if wparam.0 != 0 {
                Some(HWND(wparam.0 as *mut c_void))
            } else {
                None
            };
            app.handle_flyout_write(hint);
            LRESULT(0)
        }
        WM_FLYOUT_WRITE_DONE => {
            let raw = lparam.0 as *mut AsyncWriteResult;
            if !raw.is_null() {
                let res = unsafe { Box::from_raw(raw) };
                if let Ok((ref info, ref caps)) = res.result {
                    app.cache_driver_snapshot(&res.device_key, info.clone(), caps.clone());
                }
                if app.flyout_gen == res.flyout_gen
                    && let Some(fh) = app.flyout_hwnd
                    && fh.0 as isize == res.flyout_hwnd_raw
                {
                    apply_card_write_result(fh, &res.device_key, res.result);
                }
            }
            LRESULT(0)
        }
        WM_ASYNC_PROBE_DONE => {
            let raw = lparam.0 as *mut AsyncProbeResult;
            if !raw.is_null() {
                let res = unsafe { Box::from_raw(raw) };
                if res.probe_gen == app.probe_gen {
                    app.probe_in_flight = false;
                }
                let _ = app.apply_polled_endpoints(res.batch);
                if let Some(fh) = app.flyout_hwnd
                    && (res.flyout_gen == app.flyout_gen || res.force_reset_flyout)
                {
                    let focus = app.flyout_focus_key.clone();
                    let cards = app.build_flyout_cards_snapshot(focus.as_deref(), false);
                    if res.force_reset_flyout {
                        update_flyout(fh, cards, app.last_poll_hhmm.clone(), app.settings.language);
                    } else {
                        update_flyout_live(
                            fh,
                            cards,
                            app.last_poll_hhmm.clone(),
                            app.settings.language,
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_FLYOUT_CLOSED => {
            let closed_raw = wparam.0 as isize;
            if should_clear_flyout_on_closed(app.flyout_hwnd, closed_raw) {
                app.flyout_hwnd = None;
                app.last_flyout_closed_key = app.flyout_focus_key.take();
                app.last_flyout_closed_ms = unsafe { GetTickCount64() };
                app.set_widget_tooltip_suppressed(false);
                trim_working_set();
            }
            LRESULT(0)
        }
        WM_WIDGET_HOVER => {
            let inside = wparam.0 != 0;
            let hover_x = lparam.0 as i32;
            if app.settings.display_mode == DisplayMode::TaskbarWidget {
                let slots = build_widget_slots(
                    &app.devices,
                    app.settings.show_sleeping_in_taskbar,
                    app.settings.language,
                );
                let default_tip = format_tooltip(&app.devices, app.settings.language);
                let widget_size = app.settings.widget_size;
                if let Some(w) = app.widget.as_mut()
                    && w.set_hover_at(inside, hover_x)
                {
                    let _ = w.sync_slots(&slots, widget_size, &default_tip, false);
                }
            }
            LRESULT(0)
        }
        WM_WIDGET_CONTEXTMENU => {
            app.show_context_menu();
            LRESULT(0)
        }
        WM_WIDGET_LAYOUT => {
            app.check_widget_layout();
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            match id {
                IDM_REFRESH => {
                    let _ = app.poll_batteries(false, true);
                }
                IDM_PREFERENCES => {
                    app.open_settings_flyout();
                }
                IDM_EXIT => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                _ => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_POLL_ID => {
                    let _ = app.poll_batteries(true, false);
                }
                TIMER_DEBOUNCE_ID => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_DEBOUNCE_ID);
                    }
                    let _ = app.poll_batteries(false, true);
                }
                TIMER_LAYOUT_ID => {
                    app.check_widget_layout();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            let evt = wparam.0 as u32;
            if evt == DBT_DEVICEARRIVAL
                || evt == DBT_DEVICEREMOVECOMPLETE
                || evt == DBT_DEVNODES_CHANGED
            {
                app.schedule_debounced_refresh();
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let evt = wparam.0 as u32;
            if evt == PBT_APMRESUMEAUTOMATIC || evt == PBT_APMRESUMESUSPEND {
                app.schedule_debounced_refresh();
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            let _ = app.sync_presentation(false);
            LRESULT(0)
        }
        WM_CLOSE => unsafe {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        },
        WM_DESTROY => {
            app.cleanup();
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

static DIAG_HWND: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn diag_ctrl_handler(_ctrl_type: u32) -> BOOL {
    let raw = DIAG_HWND.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return BOOL(1);
    }
    BOOL(0)
}

fn print_widget_diag(label: &str, d: &WidgetDiag, lang: Lang) {
    let tr = i18n::strings(lang);
    console::print_line(&format!("--- [{label}] ({}) ---", tr.diag_widget_mode_tag));
    console::print_line(&format!(
        "  Shell_TrayWnd / TrayNotifyWnd : 0x{:X} / 0x{:X}",
        d.shell_tray_hwnd, d.tray_notify_hwnd
    ));
    console::print_line(&format!(
        "  Widget HWND / SetParent       : 0x{:X} | ok={} (err=0x{:08X})",
        d.widget_hwnd, d.set_parent_ok, d.set_parent_err
    ));
    console::print_line(&format!(
        "  UpdateLayeredWindow           : ok={} (err=0x{:08X}) | DPI={}",
        d.layered_ok, d.layered_err, d.dpi
    ));
    console::print_line(&format!(
        "{} {}x{} px | ({}, {}) | visible={}",
        tr.diag_widget_geom_label, d.width, d.height, d.left, d.top, d.visible
    ));
}

fn print_sync_report(label: &str, r: &TraySyncReport, lang: Lang) {
    let tr = i18n::strings(lang);
    console::print_line(&format!("--- [{label}] ({}) ---", r.action));
    console::print_line(&format!(
        "  NOTIFYICONDATAW.cbSize : {} bytes | dwState=0 ({})",
        r.cb_size, tr.diag_nid_non_hidden
    ));
    if let Some(d) = r.icon_diag {
        console::print_line(&format!(
            "{} {}x{} px | {}={}",
            tr.diag_icon_render_label, d.size, d.size, tr.diag_light_taskbar_word, d.light_taskbar
        ));
        console::print_line(&format!(
            "{} 0x{:X} | {}={}/{} | {}={}",
            tr.diag_hicon_check_label,
            r.hicon_raw,
            tr.diag_nonzero_alpha_word,
            d.nonzero_alpha_pixels,
            d.total_pixels,
            tr.diag_fallback_icon_word,
            d.used_fallback_app_icon
        ));
    } else {
        console::print_line(&format!(
            "{} 0x{:X}",
            tr.diag_hicon_reuse_label, r.hicon_raw
        ));
    }
    if r.guid_attempted {
        console::print_line(&format!(
            "  NIM_ADD (NIF_GUID)     : ok={} | GetLastError=0x{:08X} ({})",
            r.guid_ok, r.guid_err, r.guid_err
        ));
    }
    if r.uid_attempted {
        console::print_line(&format!(
            "{} ok={} | GetLastError=0x{:08X} ({})",
            tr.diag_uid_fallback_label, r.uid_ok, r.uid_err, r.uid_err
        ));
    }
    console::print_line(&format!(
        "{} ok={} | {}={}",
        tr.diag_final_result_label, r.final_ok, tr.diag_mode_word, r.active_mode
    ));
    console::print_line(&format!("{} {}", tr.diag_current_tooltip_label, r.tooltip));
}

/// Launches the single-threaded Win32 system tray event loop (returns process exit code).
pub fn run_tray() -> i32 {
    run_tray_inner(false)
}

/// Launches diagnostic tray mode (`--tray-diag`), printing `HICON`, `NIM_ADD`, `GetLastError()`,
/// active mode (`NIF_GUID` vs `hWnd+uID` fallback), and live device poll status to the console.
pub fn run_tray_diag() -> i32 {
    run_tray_inner(true)
}

fn run_tray_inner(diag: bool) -> i32 {
    enable_per_monitor_dpi_v2();

    let diag_lang = AppSettings::load_file(&default_settings_path()).language;
    let diag_tr = i18n::strings(diag_lang);

    if diag {
        console::print_line(diag_tr.diag_banner);
        if let Ok(exe) = std::env::current_exe() {
            console::print_line(&format!("{} {}", diag_tr.diag_exe_path, exe.display()));
        }
    }

    // Prevent accidental duplicate tray instances (in --tray-diag, warn instead of exiting).
    let _singleton = unsafe {
        match CreateMutexW(None, false, w!("Local\\BatteryHubTraySingleInstance")) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(h);
                    if diag {
                        console::print_line(diag_tr.diag_duplicate_warn);
                        None
                    } else {
                        return 0;
                    }
                } else {
                    Some(OwnedHandle(h))
                }
            }
            Err(_) => None,
        }
    };

    let hinstance: HINSTANCE = unsafe {
        GetModuleHandleW(None)
            .map(HINSTANCE::from)
            .unwrap_or_default()
    };
    let class_name = w!("BatteryHubTrayWindowClass");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: hinstance,
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let mut app = Box::new(TrayApp::new());
    let app_ptr: *mut TrayApp = &mut *app;

    // Hidden top-level overlapped window (NOT HWND_MESSAGE) so it receives top-level broadcasts
    // (`TaskbarCreated`, `WM_DEVICECHANGE`, `WM_POWERBROADCAST`, `WM_SETTINGCHANGE`).
    let hwnd = unsafe {
        SetLastError(NO_ERROR);
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("BatteryHub"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            Some(app_ptr as *const c_void),
        )
    };
    let Ok(hwnd) = hwnd else {
        if diag {
            let err = unsafe { GetLastError().0 };
            console::eprint_line(&format!(
                "{}: err=0x{err:08X} ({err})",
                diag_tr.diag_create_win_err
            ));
        }
        return 1;
    };
    app.hwnd = hwnd;
    if diag {
        console::print_line(&format!(
            "{} 0x{:X}",
            diag_tr.diag_hidden_hwnd, hwnd.0 as usize
        ));
        DIAG_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(diag_ctrl_handler), true);
        }
    }

    // Register for USB HID arrival/removal notifications.
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
        dbcc_reserved: 0,
        dbcc_classguid: GUID_DEVINTERFACE_HID,
        dbcc_name: [0],
    };
    unsafe {
        if let Ok(notify) = RegisterDeviceNotificationW(
            HANDLE(hwnd.0),
            (&filter as *const DEV_BROADCAST_DEVICEINTERFACE_W).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        ) {
            app.dev_notify = Some(notify);
        }
    }

    // Mount taskbar widget (default) or tray icon immediately before entering GetMessageW.
    app.init_widget();
    let initial_add = app.sync_presentation(true);
    if diag {
        console::print_line(&format!(
            "{} {:?}",
            diag_tr.diag_display_mode, app.settings.display_mode
        ));
        if let Some(wd) = app.widget_diag() {
            print_widget_diag(diag_tr.diag_initial_widget, &wd, diag_lang);
        }
        if let Some(r) = &initial_add {
            print_sync_report(diag_tr.diag_tray_fallback, r, diag_lang);
        }
    }

    // Perform initial lightweight battery poll and arm timers (10-min poll + 2s lightweight layout check).
    let poll_report = app.poll_batteries(false, false);
    if diag {
        console::print_line(&i18n::format_diag_poll_count(app.devices.len(), diag_lang));
        for d in &app.devices {
            console::print_line(&format!(
                "    - {} | pct={:?}% | online={} | charging={} | sleeping={}",
                d.name, d.percent, d.online, d.charging, d.sleeping
            ));
        }
        if let Some(wd) = app.widget_diag() {
            print_widget_diag(diag_tr.diag_after_poll_widget, &wd, diag_lang);
        }
        if let Some(r) = &poll_report {
            print_sync_report(diag_tr.diag_after_poll_tray, r, diag_lang);
        }
        console::print_line(diag_tr.diag_ready);
    }

    app.sync_layout_timer();
    trim_working_set();
    unsafe {
        let _ = SetTimer(
            Some(hwnd),
            TIMER_POLL_ID,
            app.settings.poll_interval_ms(),
            None,
        );
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if diag {
        DIAG_HWND.store(0, Ordering::SeqCst);
        console::print_line(diag_tr.diag_exited);
    }
    app.cleanup();
    msg.wParam.0 as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(key: &str, name: &str, pct: Option<u8>, chg: bool, online: bool) -> TrackedDevice {
        TrackedDevice {
            key: key.into(),
            hid_path: None,
            device_index: 0xFF,
            vid_pid: (0x3710, 0x5504),
            name: name.into(),
            custom_short_name: None,
            is_custom_name: false,
            percent: pct,
            voltage_mv: None,
            charging: chg,
            online,
            sleeping: !online,
            connection: ConnectionMode::Wireless,
            brand: Brand::Pulsar,
            protocol: ProtocolKind::Compx17,
        }
    }

    #[test]
    fn idle_guard_skips_at_3_minutes_and_handles_u32_wrap() {
        assert_eq!(compute_idle_ms(200_000, 20_000), 180_000);
        // 49.7-day u32 tick wraparound: last_input = u32::MAX - 999, now = 1000 -> 2000 ms
        assert_eq!(compute_idle_ms(1_000, u32::MAX - 999), 2_000);

        assert!(!should_skip_poll_for_idle(179_999));
        assert!(should_skip_poll_for_idle(180_000));
        assert!(should_skip_poll_for_idle(600_000));
    }

    #[test]
    fn picks_lowest_online_mouse_or_sleeping_fallback() {
        assert_eq!(pick_primary_device(&[]), None);

        let list = vec![
            dev("a", "TenZ 2.0", Some(75), false, true),
            dev("b", "Scyrox V8s", Some(61), false, true),
            dev("c", "X2H", Some(15), false, false), // sleeping should NOT override awake
        ];
        assert_eq!(pick_primary_device(&list), Some(1));
        assert_eq!(
            primary_visual_state(&list),
            IconVisualState {
                percent: Some(61),
                charging: false,
                sleeping: false
            }
        );

        // When all devices are sleeping, show lowest cached % with sleeping=true
        let all_sleep = vec![
            dev("a", "TenZ 2.0", Some(75), false, false),
            dev("b", "Scyrox V8s", Some(40), false, false),
        ];
        assert_eq!(pick_primary_device(&all_sleep), Some(1));
        assert_eq!(
            primary_visual_state(&all_sleep),
            IconVisualState {
                percent: Some(40),
                charging: false,
                sleeping: true
            }
        );
    }

    #[test]
    fn merges_wired_and_wireless_same_addr_into_one_device() {
        let mut list = Vec::new();
        // Wireless dongle sees mouse asleep/offline because cable took over
        merge_tracked_device(
            &mut list,
            dev("addr_2d7ca5", "Pulsar Link 8K", Some(75), false, false),
        );
        // Wired USB sees same mouse online + charging
        merge_tracked_device(
            &mut list,
            dev(
                "addr_2d7ca5",
                "Pulsar TenZ 2.0 Mini Misty Blue",
                Some(75),
                true,
                true,
            ),
        );
        assert_eq!(list.len(), 1);
        assert!(list[0].online);
        assert!(list[0].charging);
        assert_eq!(list[0].percent, Some(75));
    }

    #[test]
    fn formats_compact_tooltip_within_127_utf16_limit() {
        assert_eq!(
            format_tooltip(&[], Lang::Zh),
            "BatteryHub: 未检测到无线鼠标"
        );
        assert_eq!(
            format_tooltip(&[], Lang::En),
            "BatteryHub: No wireless mouse detected"
        );

        let list = vec![
            dev(
                "a",
                "Pulsar TenZ 2.0 Mini Misty Blue",
                Some(75),
                false,
                true,
            ),
            dev("b", "Scyrox V8s", Some(61), false, true),
        ];
        assert_eq!(format_tooltip(&list, Lang::Zh), "TenZ 2.0: 75% | V8s: 61%");
        assert_eq!(format_tooltip(&list, Lang::En), "TenZ 2.0: 75% | V8s: 61%");

        let charging_and_sleep = vec![
            dev("a", "Pulsar TenZ 2.0 Mini Misty Blue", Some(88), true, true),
            dev("b", "Scyrox V6s", Some(42), false, false),
        ];
        assert_eq!(
            format_tooltip(&charging_and_sleep, Lang::Zh),
            "TenZ 2.0: 88% (充电) | V6s: 42% (休眠)"
        );
        assert_eq!(
            format_tooltip(&charging_and_sleep, Lang::En),
            "TenZ 2.0: 88% (Charging) | V6s: 42% (Sleep)"
        );

        // Long multi-device tooltip must truncate cleanly within 127 UTF-16 code units
        let many: Vec<TrackedDevice> = (0..10)
            .map(|i| {
                dev(
                    &format!("k{i}"),
                    &format!("VeryLongMouseNameModel_{i}"),
                    Some(50),
                    false,
                    true,
                )
            })
            .collect();
        let tip = format_tooltip(&many, Lang::En);
        assert!(tip.encode_utf16().count() <= 127);
    }

    #[test]
    fn notify_icon_data_sets_cbsize_non_hidden_and_switches_guid_to_uid_fallback() {
        let mut slot = TrayIconSlot::new(0);
        let nid_guid = build_slot_notify_data(HWND::default(), &slot, None, Some("TenZ 2.0: 75%"));
        assert_eq!(
            nid_guid.cbSize,
            std::mem::size_of::<NOTIFYICONDATAW>() as u32
        );
        assert_eq!(nid_guid.dwState.0, 0);
        assert_eq!(nid_guid.dwStateMask.0, 0);
        assert!((nid_guid.uFlags.0 & NIF_GUID.0) != 0);
        assert_eq!(nid_guid.guidItem, TRAY_ICON_GUIDS[0]);
        assert_eq!(nid_guid.uCallbackMessage, WM_TRAY_ICON_BASE);

        slot.use_guid = false;
        let nid_uid = build_slot_notify_data(HWND::default(), &slot, None, Some("TenZ 2.0: 75%"));
        assert_eq!(
            nid_uid.cbSize,
            std::mem::size_of::<NOTIFYICONDATAW>() as u32
        );
        assert_eq!(nid_uid.dwState.0, 0);
        assert_eq!(nid_uid.uFlags.0 & NIF_GUID.0, 0);
        assert_eq!(nid_uid.uID, FALLBACK_ICON_UID_BASE);
        assert_eq!(nid_uid.guidItem, GUID::zeroed());

        // Second slot gets distinct fixed GUID and distinct callback message
        let slot1 = TrayIconSlot::new(1);
        let nid1 = build_slot_notify_data(HWND::default(), &slot1, None, Some("BXv2: 88%"));
        assert_ne!(nid1.guidItem, TRAY_ICON_GUIDS[0]);
        assert_eq!(nid1.uCallbackMessage, WM_TRAY_ICON_BASE + 1);

        // Sleeping filter hides sleeping devices when `show_sleeping == false`
        let devs = vec![
            dev(
                "k1",
                "Pulsar TenZ 2.0 Mini Misty Blue",
                Some(85),
                false,
                true,
            ),
            dev("k2", "WLmouse Beast X V2", Some(62), false, false),
        ];
        assert_eq!(select_displayed_devices(&devs, true).len(), 2);
        let active_only = select_displayed_devices(&devs, false);
        assert_eq!(active_only.len(), 1);
        assert_eq!(active_only[0].key, "k1");

        let slots = build_widget_slots(&devs, true, Lang::Zh);
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[0].short_name, "TenZ");
        assert_eq!(slots[1].short_name, "BXv2");

        // Taskbar order MUST stay stable when device 0 enters sleep (never swaps left/right).
        let mut flipped = devs.clone();
        flipped[0].online = false;
        flipped[0].sleeping = true;
        flipped[1].online = true;
        flipped[1].sleeping = false;
        let stable_slots = build_widget_slots(&flipped, true, Lang::Zh);
        assert_eq!(stable_slots.len(), 2);
        assert_eq!(stable_slots[0].device_key, "k1");
        assert_eq!(stable_slots[1].device_key, "k2");
    }

    #[test]
    fn routes_cross_device_and_shared_pid_writes_by_exact_hid_path_and_guards_flyout_close() {
        // Two mice sharing the exact same Pulsar 8K dongle `(VID, PID)` plus a Scyrox V8s dongle.
        let colls = vec![
            HidCollection {
                path: r"\\?\hid#vid_3710&pid_5504&mi_01#dongle_a".into(),
                vid: 0x3710,
                pid: 0x5504,
                usage_page: 0xFF02,
                usage: 0x0002,
                input_len: 17,
                output_len: 17,
                feature_len: 0,
                interface: Some(1),
                manufacturer: String::new(),
                product: String::new(),
                version_number: 0,
            },
            HidCollection {
                path: r"\\?\hid#vid_3710&pid_5504&mi_01#dongle_b".into(),
                vid: 0x3710,
                pid: 0x5504,
                usage_page: 0xFF02,
                usage: 0x0002,
                input_len: 17,
                output_len: 17,
                feature_len: 0,
                interface: Some(1),
                manufacturer: String::new(),
                product: String::new(),
                version_number: 0,
            },
            HidCollection {
                path: r"\\?\hid#vid_395a&pid_000e&mi_01#v8s".into(),
                vid: 0x395A,
                pid: 0x000E,
                usage_page: 0xFF00,
                usage: 0x0002,
                input_len: 64,
                output_len: 64,
                feature_len: 0,
                interface: Some(1),
                manufacturer: String::new(),
                product: String::new(),
                version_number: 0,
            },
        ];

        // Exact `hid_path` routes specifically to Dongle B even though Dongle A has identical VID/PID.
        let (c_b, spec_b) = select_write_collection(
            &colls,
            &[],
            "addr_bbbbbb",
            Some(r"\\?\hid#vid_3710&pid_5504&mi_01#dongle_b"),
            (0x3710, 0x5504),
            ConnectionMode::Wireless,
            &[(0x3710, 0x5504)],
        )
        .expect("must match Dongle B");
        assert_eq!(c_b.path, r"\\?\hid#vid_3710&pid_5504&mi_01#dongle_b");
        assert_eq!(spec_b.protocol, ProtocolKind::Compx17);

        // Cross-brand Scyrox V8s routes independently to Scyrox64 collection.
        let (c_s, spec_s) = select_write_collection(
            &colls,
            &[],
            "395a_000e",
            Some(r"\\?\hid#vid_395a&pid_000e&mi_01#v8s"),
            (0x395A, 0x000E),
            ConnectionMode::Wireless,
            &[],
        )
        .expect("must match Scyrox V8s");
        assert_eq!(c_s.path, r"\\?\hid#vid_395a&pid_000e&mi_01#v8s");
        assert_eq!(spec_s.protocol, ProtocolKind::Scyrox64);

        // Stale `WM_FLYOUT_CLOSED` from a destroyed Flyout A must NEVER clear newly opened Flyout B.
        let hwnd_a = HWND(0x1111 as *mut c_void);
        let hwnd_b = HWND(0x2222 as *mut c_void);
        assert!(!should_clear_flyout_on_closed(
            Some(hwnd_b),
            hwnd_a.0 as isize
        ));
        assert!(should_clear_flyout_on_closed(
            Some(hwnd_b),
            hwnd_b.0 as isize
        ));
        assert!(!should_clear_flyout_on_closed(None, hwnd_a.0 as isize));
    }

    #[test]
    fn classifies_write_errors_with_concise_stage_tags() {
        assert_eq!(
            classify_write_error(&ProtocolError::WriteFailed {
                stage: "online",
                detail: "mouse offline or sleeping",
            }),
            WriteErrKind::Offline
        );
        assert_eq!(
            classify_write_error(&ProtocolError::WriteFailed {
                stage: "ack",
                detail: "no write ACK and readback unchanged",
            }),
            WriteErrKind::Failed("ack")
        );
        assert_eq!(
            classify_write_error(&ProtocolError::WriteFailed {
                stage: "mismatch",
                detail: "hardware readback did not match target",
            }),
            WriteErrKind::Failed("mismatch")
        );
        assert_eq!(
            classify_write_error(&ProtocolError::WriteFailed {
                stage: "readback",
                detail: "post-write readback failed",
            }),
            WriteErrKind::Failed("readback")
        );
    }
}
