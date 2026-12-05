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
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
    NO_ERROR, POINT, RECT, SetLastError, WPARAM,
};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::{GetTickCount, GetTickCount64};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{
    NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFY_ICON_STATE,
    NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE,
    DBT_DEVNODES_CHANGED, DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W,
    DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetWindowLongPtrW, HDEVNOTIFY,
    HICON, KillTimer, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
    PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterDeviceNotificationW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
    UnregisterDeviceNotification, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU,
    WM_DESTROY, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONUP, WM_NCCREATE,
    WM_NULL, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW,
    WS_OVERLAPPED,
};
use windows::core::{BOOL, GUID, w};

use crate::battery_state::{
    BatteryCache, default_cache_path, make_device_key, now_unix_secs, resolve_target_percent,
    smooth_battery_level,
};
use crate::console;
use crate::flyout::{
    FlyoutCard, WM_FLYOUT_CLOSED, WM_FLYOUT_REFRESH, close_flyout, format_local_hhmm, open_flyout,
    should_suppress_reopen, update_flyout,
};
use crate::hid::enumerate_hid;
use crate::icon::{
    IconRenderResult, IconVisualState, enable_per_monitor_dpi_v2, is_taskbar_light_theme,
    query_tray_icon_size, render_tray_icon_checked,
};
use crate::protocol::{collection_matches, read_battery, read_driver_info};
use crate::registry::{
    ConnectionMode, CustomDevice, load_custom_devices_next_to_exe, resolve_device,
};
use crate::settings::{
    AppSettings, DisplayMode, default_settings_path, is_autostart_enabled,
    normalize_poll_interval_mins, set_autostart_enabled,
};
use crate::widget::{
    TaskbarWidget, WM_WIDGET_CLICK, WM_WIDGET_CONTEXTMENU, WM_WIDGET_HOVER, WM_WIDGET_LAYOUT,
    WidgetDiag,
};

/// Idle threshold above which background polls are skipped: 3 minutes (180,000 ms).
pub const IDLE_SKIP_MS: u64 = 3 * 60 * 1000;
/// Hot-plug (`WM_DEVICECHANGE`) / resume (`WM_POWERBROADCAST`) debounce delay (800 ms).
pub const DEVICE_DEBOUNCE_MS: u32 = 800;
/// Lightweight taskbar geometry check interval (2s; zero HID/GDI work when TrayNotifyWnd hasn't moved).
const LAYOUT_CHECK_MS: u32 = 2000;

const WM_TRAY_ICON: u32 = WM_APP + 1;
const TIMER_POLL_ID: usize = 1;
const TIMER_DEBOUNCE_ID: usize = 2;
const TIMER_LAYOUT_ID: usize = 3;
const IDM_REFRESH: usize = 1001;
const IDM_EXIT: usize = 1002;
const IDM_MODE_WIDGET: usize = 1003;
const IDM_MODE_TRAY: usize = 1004;
const IDM_POLL_5: usize = 1005;
const IDM_POLL_10: usize = 1006;
const IDM_POLL_15: usize = 1007;
const IDM_AUTOSTART: usize = 1008;
const FALLBACK_ICON_UID: u32 = 1;

/// Standard Windows `GUID_DEVINTERFACE_HID` (`{4D1E55B2-F16F-11CF-88CB-001111000030}`).
const GUID_DEVINTERFACE_HID: GUID = GUID::from_u128(0x4d1e55b2_f16f_11cf_88cb_001111000030);

/// Fixed `NIF_GUID` for Windows 11 tray settings persistence (distinct for Debug vs Release so
/// `target\debug` and `target\release` binaries never collide in Win11's path-bound GUID table).
#[cfg(not(debug_assertions))]
const TRAY_ICON_GUID: GUID = GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d2);
#[cfg(debug_assertions)]
const TRAY_ICON_GUID: GUID = GUID::from_u128(0x7c4b9e21_8d3a_4f5e_9a12_6b0e3f81c4d3);

/// Logical wireless mouse state tracked in tray memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedDevice {
    pub key: String,
    pub name: String,
    pub is_custom_name: bool,
    pub percent: Option<u8>,
    pub voltage_mv: Option<u16>,
    pub charging: bool,
    pub online: bool,
    pub sleeping: bool,
    pub connection: ConnectionMode,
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
    trimmed.to_string()
}

/// Selects the primary mouse index to display in the 1-slot taskbar icon:
/// prefers online (awake) mice over sleeping mice; among equals, prefers lowest battery %
/// (non-charging before charging on equal %).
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
            *existing = incoming;
            if keep_custom {
                existing.name = prev_name;
                existing.is_custom_name = true;
            }
        } else if incoming.online && incoming.charging {
            existing.charging = true;
        }
    } else {
        list.push(incoming);
    }
}

/// Formats the native Windows tray Tooltip (`<= 127` UTF-16 code units), listing all connected
/// wireless mice, e.g. `TenZ 2.0: 75% | V8s: 61%`.
pub fn format_tooltip(devices: &[TrackedDevice]) -> String {
    if devices.is_empty() {
        return "BatteryHub: 未检测到无线鼠标".to_string();
    }

    let mut parts = Vec::with_capacity(devices.len());
    for d in devices {
        let short = shorten_tooltip_name(&d.name, d.is_custom_name);
        let item = match (d.percent, d.online, d.charging) {
            (Some(p), true, true) => format!("{short}: {p}% (充电)"),
            (Some(p), true, false) => format!("{short}: {p}%"),
            (Some(p), false, _) => format!("{short}: {p}% (休眠)"),
            (None, false, _) => format!("{short}: 休眠"),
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
    widget: Option<TaskbarWidget>,
    flyout_hwnd: Option<HWND>,
    last_flyout_closed_ms: u64,
    last_poll_hhmm: String,
    icon_added: bool,
    use_guid: bool,
    current_icon: Option<HICON>,
    last_visual: Option<(IconVisualState, i32, bool)>,
    last_tooltip: String,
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
            widget: None,
            flyout_hwnd: None,
            last_flyout_closed_ms: 0,
            last_poll_hhmm: format_local_hhmm(),
            icon_added: false,
            use_guid: true,
            current_icon: None,
            last_visual: None,
            last_tooltip: String::new(),
        }
    }

    fn init_widget(&mut self) {
        if !self.hwnd.0.is_null() && self.widget.is_none() {
            self.widget = Some(TaskbarWidget::new(self.hwnd));
        }
    }

    fn remove_tray_icon(&mut self) {
        if self.icon_added {
            let nid = self.build_notify_data(None, None);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.icon_added = false;
            self.last_visual = None;
            self.last_tooltip.clear();
        }
        if let Some(icon) = self.current_icon.take() {
            unsafe {
                let _ = DestroyIcon(icon);
            }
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
    /// - `TaskbarWidget`: mounts & paints `[🖱️ 86%]` in `Shell_TrayWnd` and hides the duplicate tray icon;
    ///   automatically falls back to the Stage 2 tray icon if `Shell_TrayWnd`/`TrayNotifyWnd` is unavailable.
    /// - `TrayIconOnly`: destroys any taskbar widget and updates the Stage 2 tray digit icon.
    fn sync_presentation(&mut self, force_readd: bool) -> Option<TraySyncReport> {
        let visual = primary_visual_state(&self.devices);
        let tooltip = format_tooltip(&self.devices);

        match self.settings.display_mode {
            DisplayMode::TaskbarWidget => {
                self.init_widget();
                let widget_ok = self
                    .widget
                    .as_mut()
                    .is_some_and(|w| w.sync(visual, &tooltip, force_readd));
                if widget_ok {
                    // Hide duplicate Stage 2 tray icon while taskbar widget is active.
                    self.remove_tray_icon();
                    None
                } else {
                    // Smooth fallback to classic tray digit icon if taskbar cannot be hosted.
                    self.sync_tray_icon(force_readd)
                }
            }
            DisplayMode::TrayIconOnly => {
                if let Some(w) = self.widget.as_mut() {
                    w.destroy();
                }
                self.sync_tray_icon(force_readd)
            }
        }
    }

    fn check_widget_layout(&mut self) {
        if self.settings.display_mode != DisplayMode::TaskbarWidget {
            return;
        }
        let visual = primary_visual_state(&self.devices);
        let tooltip = format_tooltip(&self.devices);
        self.init_widget();
        let ok = self
            .widget
            .as_mut()
            .is_some_and(|w| w.check_layout(visual, &tooltip));
        if ok {
            if self.icon_added {
                self.remove_tray_icon();
            }
        } else if !self.icon_added {
            let _ = self.sync_tray_icon(true);
        }
    }

    fn set_display_mode(&mut self, mode: DisplayMode) {
        if self.settings.display_mode == mode {
            return;
        }
        self.settings.display_mode = mode;
        let _ = self.settings.save_file(&self.settings_path);
        self.sync_layout_timer();
        let _ = self.sync_presentation(true);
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

    fn flyout_anchor_rect(&self) -> RECT {
        if self.settings.display_mode == DisplayMode::TaskbarWidget
            && let Some(rc) = self.widget.as_ref().and_then(|w| w.window_rect())
        {
            return rc;
        }
        if self.icon_added {
            let ident = NOTIFYICONIDENTIFIER {
                cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
                hWnd: self.hwnd,
                uID: if self.use_guid { 0 } else { FALLBACK_ICON_UID },
                guidItem: if self.use_guid {
                    TRAY_ICON_GUID
                } else {
                    GUID::zeroed()
                },
            };
            if let Ok(rc) = unsafe { Shell_NotifyIconGetRect(&ident) }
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

    /// Lazily reads `read_driver_info()` ONLY for currently online mice right when the user clicks
    /// to open or refresh the flyout. Sleeping mice are NEVER woken and show cached battery state.
    fn collect_flyout_cards(&mut self) -> Vec<FlyoutCard> {
        let any_online = self.devices.iter().any(|d| d.online);
        let colls = if any_online {
            enumerate_hid()
        } else {
            Vec::new()
        };

        let mut cache_dirty = false;
        let mut cards = Vec::with_capacity(self.devices.len());

        for dev in &mut self.devices {
            let mut driver_info = None;
            if dev.online {
                // Find the matching HID collection for this online logical device.
                for coll in &colls {
                    let Some(resolved) = resolve_device(coll.vid, coll.pid, &self.custom_devices)
                    else {
                        continue;
                    };
                    if !collection_matches(coll, &resolved.spec) {
                        continue;
                    }
                    let key_match = self
                        .last_key_by_vid_pid
                        .iter()
                        .any(|((v, p), k)| *v == coll.vid && *p == coll.pid && k == &dev.key)
                        || make_device_key(None, coll.vid, coll.pid) == dev.key;
                    if !key_match || resolved.spec.connection != dev.connection {
                        continue;
                    }
                    if let Ok(info) = read_driver_info(coll, &resolved.spec) {
                        if !dev.is_custom_name
                            && let Some(model) = info.detected_model
                            && dev.name != model
                        {
                            dev.name = model.to_string();
                            if let Some(cached) = self.cache.get(&dev.key).cloned() {
                                self.cache.upsert(
                                    &dev.key,
                                    cached.level,
                                    cached.level_ts,
                                    cached.seen_ts,
                                    Some(model),
                                );
                                cache_dirty = true;
                            }
                        }
                        driver_info = Some(info);
                        break;
                    }
                }
            }

            cards.push(FlyoutCard {
                name: dev.name.clone(),
                percent: dev.percent,
                voltage_mv: dev.voltage_mv,
                charging: dev.charging,
                online: dev.online,
                connection: dev.connection,
                driver: driver_info,
            });
        }

        if cache_dirty {
            let _ = self.cache.save_file(&self.cache_path);
            let _ = self.sync_presentation(false);
        }
        cards
    }

    fn toggle_flyout(&mut self) {
        if let Some(fh) = self.flyout_hwnd.take() {
            close_flyout(fh);
            self.last_flyout_closed_ms = unsafe { GetTickCount64() };
            return;
        }
        let now_ms = unsafe { GetTickCount64() };
        if should_suppress_reopen(now_ms, self.last_flyout_closed_ms) {
            return;
        }
        let cards = self.collect_flyout_cards();
        let anchor = self.flyout_anchor_rect();
        self.flyout_hwnd = open_flyout(self.hwnd, anchor, cards, self.last_poll_hhmm.clone());
    }

    fn refresh_open_flyout(&mut self) {
        let _ = self.poll_batteries(false, true);
        if let Some(fh) = self.flyout_hwnd {
            let cards = self.collect_flyout_cards();
            update_flyout(fh, cards, self.last_poll_hhmm.clone());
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

    fn build_notify_data(&self, icon: Option<HICON>, tooltip: Option<&str>) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: if self.use_guid { 0 } else { FALLBACK_ICON_UID },
            uCallbackMessage: WM_TRAY_ICON,
            dwState: NOTIFY_ICON_STATE(0),
            dwStateMask: NOTIFY_ICON_STATE(0),
            guidItem: if self.use_guid {
                TRAY_ICON_GUID
            } else {
                GUID::zeroed()
            },
            ..Default::default()
        };
        let mut flags = NIF_MESSAGE;
        if self.use_guid {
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

    /// Calls `Shell_NotifyIconW(NIM_ADD)` with automatic `NIF_GUID` -> `hWnd + uID` fallback.
    fn try_add_icon(
        &mut self,
        icon_handle: HICON,
        tooltip: &str,
        report: &mut TraySyncReport,
    ) -> bool {
        if self.use_guid {
            report.guid_attempted = true;
            let nid_guid = self.build_notify_data(Some(icon_handle), Some(tooltip));
            let (ok1, err1) = unsafe {
                SetLastError(NO_ERROR);
                let ok = Shell_NotifyIconW(NIM_ADD, &nid_guid).as_bool();
                let err = GetLastError().0;
                (ok, err)
            };
            if ok1 {
                report.guid_ok = true;
                report.guid_err = 0;
                report.active_mode = "NIF_GUID";
                return true;
            }
            // Retry once after NIM_DELETE in case a previously force-killed instance left a stale GUID slot.
            let (ok2, err2) = unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid_guid);
                SetLastError(NO_ERROR);
                let ok = Shell_NotifyIconW(NIM_ADD, &nid_guid).as_bool();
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
            // Permanently switch to classic hWnd + uID mode for this session.
            self.use_guid = false;
        }

        report.uid_attempted = true;
        let nid_uid = self.build_notify_data(Some(icon_handle), Some(tooltip));
        let (ok_uid1, err_uid1) = unsafe {
            SetLastError(NO_ERROR);
            let ok = Shell_NotifyIconW(NIM_ADD, &nid_uid).as_bool();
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
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid_uid);
            SetLastError(NO_ERROR);
            let ok = Shell_NotifyIconW(NIM_ADD, &nid_uid).as_bool();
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

    fn sync_tray_icon(&mut self, force_readd: bool) -> Option<TraySyncReport> {
        if self.hwnd.0.is_null() {
            return None;
        }
        let visual = primary_visual_state(&self.devices);
        let size = query_tray_icon_size();
        let light = is_taskbar_light_theme();
        let tooltip = format_tooltip(&self.devices);

        let visual_key = (visual, size, light);
        let need_new_icon = self.current_icon.is_none() || self.last_visual != Some(visual_key);
        let need_update =
            force_readd || !self.icon_added || need_new_icon || self.last_tooltip != tooltip;
        if !need_update {
            return None;
        }

        let icon_diag = if need_new_icon {
            Some(render_tray_icon_checked(size, visual, light))
        } else {
            None
        };
        let new_icon = icon_diag.and_then(|d| d.hicon);
        let active_icon = new_icon.or(self.current_icon);

        let mut report = TraySyncReport {
            action: if !self.icon_added || force_readd {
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
            active_mode: if self.use_guid {
                "NIF_GUID"
            } else {
                "hWnd + uID (fallback)"
            },
            tooltip: tooltip.clone(),
        };

        let Some(icon_handle) = active_icon else {
            report.active_mode = "NO_HICON";
            return Some(report);
        };

        let ok = if !self.icon_added || force_readd {
            self.try_add_icon(icon_handle, &tooltip, &mut report)
        } else {
            let nid = self.build_notify_data(Some(icon_handle), Some(&tooltip));
            let mod_ok = unsafe {
                SetLastError(NO_ERROR);
                Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool()
            };
            if mod_ok {
                true
            } else {
                report.action = "NIM_MODIFY->NIM_ADD";
                self.try_add_icon(icon_handle, &tooltip, &mut report)
            }
        };

        report.final_ok = ok;
        if ok {
            self.icon_added = true;
            self.last_visual = Some(visual_key);
            self.last_tooltip = tooltip;
        }

        if let Some(fresh) = new_icon
            && let Some(old) = self.current_icon.replace(fresh)
        {
            unsafe {
                let _ = DestroyIcon(old);
            }
        }

        Some(report)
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

        let colls = enumerate_hid();
        let now = now_unix_secs();
        let mut seen_instances: Vec<String> = Vec::new();
        let mut next_devices: Vec<TrackedDevice> = Vec::new();
        let mut cache_dirty = false;

        for coll in &colls {
            let Some((spec, resolved_name, is_custom)) =
                resolve_device(coll.vid, coll.pid, &self.custom_devices)
                    .map(|r| (r.spec, r.display_name.to_string(), r.is_custom))
            else {
                continue;
            };
            if !collection_matches(coll, &spec) {
                continue;
            }
            let instance_key = format!(
                "{:04x}:{:04x}:{}",
                coll.vid,
                coll.pid,
                coll.instance_prefix().to_ascii_lowercase()
            );
            if seen_instances.iter().any(|k| k == &instance_key) {
                continue;
            }
            seen_instances.push(instance_key);

            // Strictly call ONLY lightweight `read_battery()` (opens & immediately closes HID handle).
            match read_battery(coll, &spec) {
                Ok(bat) if bat.online => {
                    let key = make_device_key(bat.device_addr, coll.vid, coll.pid);
                    self.remember_vid_pid_key(coll.vid, coll.pid, &key);

                    let charging = bat.charging.unwrap_or(false);
                    let target = resolve_target_percent(
                        spec.protocol,
                        bat.percent,
                        bat.voltage_percent,
                        charging,
                    );

                    let prev_cached = self.cache.get(&key).cloned();
                    let display_name = if is_custom {
                        resolved_name.clone()
                    } else if let Some(model) = bat.detected_model {
                        model.to_string()
                    } else if let Some(cached_name) =
                        prev_cached.as_ref().and_then(|c| c.name.as_deref())
                    {
                        cached_name.to_string()
                    } else {
                        resolved_name.clone()
                    };

                    let display_pct = target.map(|t| {
                        let (lvl, lvl_ts) = smooth_battery_level(
                            prev_cached.as_ref(),
                            t,
                            bat.percent,
                            charging,
                            now,
                        );
                        let persist_name = if is_custom {
                            Some(resolved_name.as_str())
                        } else {
                            bat.detected_model
                        };
                        self.cache.upsert(&key, lvl, lvl_ts, now, persist_name);
                        cache_dirty = true;
                        lvl
                    });

                    merge_tracked_device(
                        &mut next_devices,
                        TrackedDevice {
                            key,
                            name: display_name,
                            is_custom_name: is_custom,
                            percent: display_pct,
                            voltage_mv: bat.voltage_mv,
                            charging,
                            online: true,
                            sleeping: false,
                            connection: spec.connection,
                        },
                    );
                }
                Ok(bat) => {
                    // Mouse asleep or unlinked behind active receiver -> preserve last cached level!
                    let key = if bat.device_addr.is_some() {
                        let k = make_device_key(bat.device_addr, coll.vid, coll.pid);
                        self.remember_vid_pid_key(coll.vid, coll.pid, &k);
                        k
                    } else {
                        self.lookup_remembered_key(coll.vid, coll.pid)
                            .map(str::to_string)
                            .unwrap_or_else(|| make_device_key(None, coll.vid, coll.pid))
                    };
                    let cached = self.cache.get(&key);
                    let prev_mem = self.devices.iter().find(|d| d.key == key);
                    let pct = prev_mem
                        .and_then(|d| d.percent)
                        .or_else(|| cached.map(|c| c.level));
                    let name = if is_custom {
                        resolved_name.clone()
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
                            name,
                            is_custom_name: is_custom,
                            percent: pct,
                            voltage_mv: None,
                            charging: false,
                            online: false,
                            sleeping: true,
                            connection: spec.connection,
                        },
                    );
                }
                Err(_) => {
                    // Transient timeout / sleeping mouse -> keep last known cached level, never zero out.
                    let key = self
                        .lookup_remembered_key(coll.vid, coll.pid)
                        .map(str::to_string)
                        .unwrap_or_else(|| make_device_key(None, coll.vid, coll.pid));
                    let cached = self.cache.get(&key);
                    let prev_mem = self.devices.iter().find(|d| d.key == key);
                    let pct = prev_mem
                        .and_then(|d| d.percent)
                        .or_else(|| cached.map(|c| c.level));
                    let name = if is_custom {
                        resolved_name.clone()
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
                            name,
                            is_custom_name: is_custom,
                            percent: pct,
                            voltage_mv: None,
                            charging: false,
                            online: false,
                            sleeping: true,
                            connection: spec.connection,
                        },
                    );
                }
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
        if let Some(fh) = self.flyout_hwnd.take() {
            close_flyout(fh);
            self.last_flyout_closed_ms = unsafe { GetTickCount64() };
        }
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return;
            };
            let is_widget = self.settings.display_mode == DisplayMode::TaskbarWidget;
            let poll_mins = normalize_poll_interval_mins(self.settings.poll_interval_mins);
            let autostart_on = is_autostart_enabled();

            let _ = AppendMenuW(hmenu, MF_STRING, IDM_REFRESH, w!("立即刷新"));
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(
                hmenu,
                MF_STRING | if is_widget { MF_CHECKED } else { MF_UNCHECKED },
                IDM_MODE_WIDGET,
                w!("显示模式：任务栏挂件"),
            );
            let _ = AppendMenuW(
                hmenu,
                MF_STRING | if !is_widget { MF_CHECKED } else { MF_UNCHECKED },
                IDM_MODE_TRAY,
                w!("显示模式：仅托盘图标"),
            );

            if let Ok(poll_sub) = CreatePopupMenu() {
                let _ = AppendMenuW(
                    poll_sub,
                    MF_STRING
                        | if poll_mins == 5 {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_POLL_5,
                    w!("5 分钟"),
                );
                let _ = AppendMenuW(
                    poll_sub,
                    MF_STRING
                        | if poll_mins == 10 {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_POLL_10,
                    w!("10 分钟"),
                );
                let _ = AppendMenuW(
                    poll_sub,
                    MF_STRING
                        | if poll_mins == 15 {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_POLL_15,
                    w!("15 分钟"),
                );
                let _ = AppendMenuW(hmenu, MF_POPUP, poll_sub.0 as usize, w!("轮询间隔"));
            }

            let _ = AppendMenuW(
                hmenu,
                MF_STRING
                    | if autostart_on {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    },
                IDM_AUTOSTART,
                w!("开机自启"),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(hmenu, MF_STRING, IDM_EXIT, w!("退出"));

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
        self.remove_tray_icon();
    }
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
        app.icon_added = false;
        if let Some(w) = app.widget.as_mut() {
            w.destroy();
        }
        let _ = app.sync_presentation(true);
        return LRESULT(0);
    }

    match msg {
        WM_TRAY_ICON => {
            let mouse_msg = (lparam.0 as u32) & 0xFFFF;
            if mouse_msg == WM_LBUTTONUP {
                app.toggle_flyout();
            } else if mouse_msg == WM_RBUTTONUP || mouse_msg == WM_CONTEXTMENU {
                app.show_context_menu();
            }
            LRESULT(0)
        }
        WM_WIDGET_CLICK => {
            app.toggle_flyout();
            LRESULT(0)
        }
        WM_FLYOUT_REFRESH => {
            app.refresh_open_flyout();
            LRESULT(0)
        }
        WM_FLYOUT_CLOSED => {
            app.flyout_hwnd = None;
            app.last_flyout_closed_ms = unsafe { GetTickCount64() };
            LRESULT(0)
        }
        WM_WIDGET_HOVER => {
            let hovered = wparam.0 != 0;
            if app.settings.display_mode == DisplayMode::TaskbarWidget
                && let Some(w) = app.widget.as_mut()
                && w.set_hovered(hovered)
            {
                let visual = primary_visual_state(&app.devices);
                let tip = format_tooltip(&app.devices);
                let _ = w.sync(visual, &tip, false);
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
                IDM_MODE_WIDGET => {
                    app.set_display_mode(DisplayMode::TaskbarWidget);
                }
                IDM_MODE_TRAY => {
                    app.set_display_mode(DisplayMode::TrayIconOnly);
                }
                IDM_POLL_5 => app.set_poll_interval_mins(5),
                IDM_POLL_10 => app.set_poll_interval_mins(10),
                IDM_POLL_15 => app.set_poll_interval_mins(15),
                IDM_AUTOSTART => {
                    let _ = set_autostart_enabled(!is_autostart_enabled());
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

fn print_widget_diag(label: &str, d: &WidgetDiag) {
    console::print_line(&format!("--- [{label}] (任务栏挂件模式) ---"));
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
        "  尺寸 / 任务栏内坐标 / 可见性   : {}x{} px | ({}, {}) | visible={}",
        d.width, d.height, d.left, d.top, d.visible
    ));
}

fn print_sync_report(label: &str, r: &TraySyncReport) {
    console::print_line(&format!("--- [{label}] ({}) ---", r.action));
    console::print_line(&format!(
        "  NOTIFYICONDATAW.cbSize : {} bytes | dwState=0 (非隐藏)",
        r.cb_size
    ));
    if let Some(d) = r.icon_diag {
        console::print_line(&format!(
            "  图标渲染尺寸/主题      : {}x{} px | 浅色任务栏={}",
            d.size, d.size, d.light_taskbar
        ));
        console::print_line(&format!(
            "  HICON 句柄与像素检查   : 0x{:X} | 非透明像素={}/{} | 回退系统图标={}",
            r.hicon_raw, d.nonzero_alpha_pixels, d.total_pixels, d.used_fallback_app_icon
        ));
    } else {
        console::print_line(&format!("  HICON 复用句柄         : 0x{:X}", r.hicon_raw));
    }
    if r.guid_attempted {
        console::print_line(&format!(
            "  NIM_ADD (NIF_GUID)     : ok={} | GetLastError=0x{:08X} ({})",
            r.guid_ok, r.guid_err, r.guid_err
        ));
    }
    if r.uid_attempted {
        console::print_line(&format!(
            "  NIM_ADD (hWnd+uID回退) : ok={} | GetLastError=0x{:08X} ({})",
            r.uid_ok, r.uid_err, r.uid_err
        ));
    }
    console::print_line(&format!(
        "  最终结果 / 实际模式    : ok={} | 模式={}",
        r.final_ok, r.active_mode
    ));
    console::print_line(&format!("  当前 Tooltip           : {}", r.tooltip));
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

    if diag {
        console::print_line("=== BatteryHub 托盘诊断模式 (--tray-diag) ===");
        if let Ok(exe) = std::env::current_exe() {
            console::print_line(&format!("  当前程序路径           : {}", exe.display()));
        }
    }

    // Prevent accidental duplicate tray instances (in --tray-diag, warn instead of exiting).
    let _singleton = unsafe {
        match CreateMutexW(None, false, w!("Local\\BatteryHubTraySingleInstance")) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(h);
                    if diag {
                        console::print_line(
                            "  [提示] 检测到后台已有另一个 battery_hub.exe 正在运行，诊断将继续注册测试图标（建议先退出旧实例以免 GUID 冲突）。",
                        );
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
                "  [错误] CreateWindowExW 失败: err=0x{err:08X} ({err})"
            ));
        }
        return 1;
    };
    app.hwnd = hwnd;
    if diag {
        console::print_line(&format!(
            "  隐藏消息窗口 HWND      : 0x{:X}",
            hwnd.0 as usize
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
            "  当前显示模式 (settings.txt) : {:?}",
            app.settings.display_mode
        ));
        if let Some(wd) = app.widget_diag() {
            print_widget_diag("首次挂件挂载", &wd);
        }
        if let Some(r) = &initial_add {
            print_sync_report("托盘图标模式/回退 NIM_ADD", r);
        }
    }

    // Perform initial lightweight battery poll and arm timers (10-min poll + 2s lightweight layout check).
    let poll_report = app.poll_batteries(false, false);
    if diag {
        console::print_line(&format!(
            "  首次轻量电量扫描       : 发现 {} 台白名单/自定义无线鼠标",
            app.devices.len()
        ));
        for d in &app.devices {
            console::print_line(&format!(
                "    - {} | pct={:?}% | online={} | charging={} | sleeping={}",
                d.name, d.percent, d.online, d.charging, d.sleeping
            ));
        }
        if let Some(wd) = app.widget_diag() {
            print_widget_diag("首次轮询后挂件状态", &wd);
        }
        if let Some(r) = &poll_report {
            print_sync_report("首次轮询后托盘更新", r);
        }
        console::print_line(
            "诊断已就绪：请查看任务栏右下角 `[🖱️ 86%]` 挂件或托盘图标；右键菜单可切换模式或选『退出』，按 Ctrl+C 结束诊断。",
        );
    }

    app.sync_layout_timer();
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
        console::print_line("诊断模式已退出并清理托盘图标。");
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
            name: name.into(),
            is_custom_name: false,
            percent: pct,
            voltage_mv: None,
            charging: chg,
            online,
            sleeping: !online,
            connection: ConnectionMode::Wireless,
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
        assert_eq!(format_tooltip(&[]), "BatteryHub: 未检测到无线鼠标");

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
        assert_eq!(format_tooltip(&list), "TenZ 2.0: 75% | V8s: 61%");

        let charging_and_sleep = vec![
            dev("a", "Pulsar TenZ 2.0 Mini Misty Blue", Some(88), true, true),
            dev("b", "Scyrox V6s", Some(42), false, false),
        ];
        assert_eq!(
            format_tooltip(&charging_and_sleep),
            "TenZ 2.0: 88% (充电) | V6s: 42% (休眠)"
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
        let tip = format_tooltip(&many);
        assert!(tip.encode_utf16().count() <= 127);
    }

    #[test]
    fn notify_icon_data_sets_cbsize_non_hidden_and_switches_guid_to_uid_fallback() {
        let mut app = TrayApp::new();
        let nid_guid = app.build_notify_data(None, Some("TenZ 2.0: 75%"));
        assert_eq!(
            nid_guid.cbSize,
            std::mem::size_of::<NOTIFYICONDATAW>() as u32
        );
        assert_eq!(nid_guid.dwState.0, 0);
        assert_eq!(nid_guid.dwStateMask.0, 0);
        assert!((nid_guid.uFlags.0 & NIF_GUID.0) != 0);
        assert_eq!(nid_guid.guidItem, TRAY_ICON_GUID);

        app.use_guid = false;
        let nid_uid = app.build_notify_data(None, Some("TenZ 2.0: 75%"));
        assert_eq!(
            nid_uid.cbSize,
            std::mem::size_of::<NOTIFYICONDATAW>() as u32
        );
        assert_eq!(nid_uid.dwState.0, 0);
        assert_eq!(nid_uid.uFlags.0 & NIF_GUID.0, 0);
        assert_eq!(nid_uid.uID, FALLBACK_ICON_UID);
        assert_eq!(nid_uid.guidItem, GUID::zeroed());
    }
}
