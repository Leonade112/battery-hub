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
use windows::core::{BOOL, GUID, PCWSTR, w};

use crate::battery_state::{
    BatteryCache, SiblingEndpoint, default_cache_path, make_device_key, now_unix_secs,
    resolve_canonical_key, resolve_target_percent, smooth_battery_level,
};
use crate::console;
use crate::flyout::{
    FlyoutCard, WM_FLYOUT_CLOSED, WM_FLYOUT_REFRESH, WM_FLYOUT_TOGGLE_LANG, WM_FLYOUT_WRITE,
    WriteErrKind, apply_card_write_result, close_flyout, format_local_hhmm, open_flyout,
    should_suppress_reopen, take_pending_write, update_flyout, update_flyout_language,
};
use crate::hid::enumerate_hid;
use crate::i18n::{self, Lang};
use crate::icon::{
    IconRenderResult, IconVisualState, enable_per_monitor_dpi_v2, is_taskbar_light_theme,
    query_tray_icon_size, render_tray_icon_checked,
};
use crate::protocol::{
    DriverInfo, ProtocolError, WriteCaps, WriteParam, collection_matches, read_battery,
    read_driver_info, write_capabilities, write_param_and_readback,
};
use crate::registry::{
    Brand, ConnectionMode, CustomDevice, ProtocolKind, load_custom_devices_next_to_exe,
    resolve_device,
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
const WM_FLYOUT_WRITE_DONE: u32 = WM_APP + 11;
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
const IDM_LANG_ZH: usize = 1009;
const IDM_LANG_EN: usize = 1010;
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
fn execute_write_worker(
    device_key: &str,
    dev_conn: ConnectionMode,
    param: WriteParam,
    driver_hint: Option<DriverInfo>,
    vid_pids: &[(u16, u16)],
    custom_devices: &[CustomDevice],
) -> Result<(DriverInfo, WriteCaps), WriteErrKind> {
    let colls = enumerate_hid();
    let mut matched: Option<(&crate::hid::HidCollection, crate::registry::DeviceSpec)> = None;
    for coll in &colls {
        let Some(resolved) = resolve_device(coll.vid, coll.pid, custom_devices) else {
            continue;
        };
        if !collection_matches(coll, &resolved.spec) {
            continue;
        }
        let key_match = vid_pids.contains(&(coll.vid, coll.pid))
            || make_device_key(None, coll.vid, coll.pid) == device_key;
        if key_match && resolved.spec.connection == dev_conn {
            matched = Some((coll, resolved.spec));
            break;
        }
    }

    let Some((coll, spec)) = matched else {
        return Err(WriteErrKind::Offline);
    };

    let current_info = match driver_hint {
        Some(info) => info,
        None => read_driver_info(coll, &spec).map_err(|e| classify_write_error(&e))?,
    };

    match write_param_and_readback(coll, &spec, &current_info, param) {
        Ok(fresh_info) => {
            let fresh_caps = write_capabilities(&spec, &fresh_info);
            Ok((fresh_info, fresh_caps))
        }
        Err(err) => Err(classify_write_error(&err)),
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
    flyout_gen: u64,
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
            flyout_gen: 0,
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
        let tooltip = format_tooltip(&self.devices, self.settings.language);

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
        let tooltip = format_tooltip(&self.devices, self.settings.language);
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
            let mut caps = WriteCaps::default();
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
                                    cached.charging,
                                );
                                cache_dirty = true;
                            }
                        }
                        caps = write_capabilities(&resolved.spec, &info);
                        driver_info = Some(info);
                        break;
                    }
                }
            }

            cards.push(FlyoutCard {
                device_key: dev.key.clone(),
                name: dev.name.clone(),
                percent: dev.percent,
                voltage_mv: dev.voltage_mv,
                charging: dev.charging,
                online: dev.online,
                connection: dev.connection,
                protocol: dev.protocol,
                driver: driver_info,
                caps,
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
        self.flyout_gen = self.flyout_gen.wrapping_add(1);
        self.flyout_hwnd = open_flyout(
            self.hwnd,
            anchor,
            cards,
            self.last_poll_hhmm.clone(),
            self.settings.language,
        );
    }

    fn refresh_open_flyout(&mut self) {
        let _ = self.poll_batteries(false, true);
        if let Some(fh) = self.flyout_hwnd {
            let cards = self.collect_flyout_cards();
            update_flyout(
                fh,
                cards,
                self.last_poll_hhmm.clone(),
                self.settings.language,
            );
        }
    }

    /// Offloads a verified hardware parameter write + live readback to a one-shot ephemeral worker
    /// thread (`std::thread::Builder::spawn`), keeping the Win32 UI thread 100% responsive and
    /// leaving zero background threads or heap residency once the write completes.
    fn handle_flyout_write(&mut self) {
        let Some(fh) = self.flyout_hwnd else {
            return;
        };
        let Some(req) = take_pending_write(fh) else {
            return;
        };
        let Some(dev_conn) = self
            .devices
            .iter()
            .find(|d| d.key == req.device_key && d.online)
            .map(|d| d.connection)
        else {
            apply_card_write_result(fh, &req.device_key, Err(WriteErrKind::Offline));
            return;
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
        let device_key = req.device_key;
        let device_key_fallback = device_key.clone();
        let param = req.param;
        let driver_hint = req.driver_hint;

        let spawned = std::thread::Builder::new()
            .name("bh-write".into())
            .spawn(move || {
                let result = execute_write_worker(
                    &device_key,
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
        let tooltip = format_tooltip(&self.devices, self.settings.language);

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
        let mut raw_reads = Vec::new();

        // Phase 1: poll all matched collections first (short-lived HID handles) so wired & wireless
        // endpoints of the same physical mouse can be cross-linked before key resolution & smoothing.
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
            let read_res = read_battery(coll, &spec);
            raw_reads.push((coll.vid, coll.pid, spec, resolved_name, is_custom, read_res));
        }

        // Collect all known wireless sibling keys (from this poll's wireless endpoints + previous
        // tracked memory) so wired endpoints without an RF address inherit their sibling's key.
        let mut sibling_keys: Vec<(String, Brand, ProtocolKind, ConnectionMode, bool)> = Vec::new();
        for &(vid, pid, spec, _, _, ref read_res) in &raw_reads {
            if spec.connection != ConnectionMode::Wireless {
                continue;
            }
            let (addr, online) = match read_res {
                Ok(bat) => (bat.device_addr, bat.online),
                Err(_) => (None, false),
            };
            let k = if let Some([a0, a1, a2]) = addr
                && (a0 != 0 || a1 != 0 || a2 != 0)
            {
                format!("addr_{a0:02x}{a1:02x}{a2:02x}")
            } else if let Some(rem) = self.lookup_remembered_key(vid, pid) {
                rem.to_string()
            } else {
                make_device_key(None, vid, pid)
            };
            sibling_keys.push((k, spec.brand, spec.protocol, spec.connection, online));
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
        raw_reads.sort_by_key(|r| matches!(r.5, Ok(ref b) if b.charging == Some(true)));

        // Phase 2: resolve canonical keys (wired & wireless unified), smooth via `battery_state`,
        // persist cache, and merge endpoints of the same physical mouse.
        let mut next_devices: Vec<TrackedDevice> = Vec::new();
        let mut cache_dirty = false;

        for (vid, pid, spec, resolved_name, is_custom, read_res) in raw_reads {
            let remembered = self.lookup_remembered_key(vid, pid).map(str::to_string);
            match read_res {
                Ok(bat) if bat.online => {
                    let key = resolve_canonical_key(
                        bat.device_addr,
                        vid,
                        pid,
                        spec.brand,
                        spec.protocol,
                        spec.connection,
                        remembered.as_deref(),
                        &sibling_refs,
                        &self.cache,
                    );
                    self.remember_vid_pid_key(vid, pid, &key);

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
                        self.cache
                            .upsert(&key, lvl, lvl_ts, now, persist_name, charging);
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
                            brand: spec.brand,
                            protocol: spec.protocol,
                        },
                    );
                }
                Ok(bat) => {
                    // Mouse asleep or unlinked behind active receiver -> preserve last cached level!
                    let key = resolve_canonical_key(
                        bat.device_addr,
                        vid,
                        pid,
                        spec.brand,
                        spec.protocol,
                        spec.connection,
                        remembered.as_deref(),
                        &sibling_refs,
                        &self.cache,
                    );
                    if bat.device_addr.is_some() {
                        self.remember_vid_pid_key(vid, pid, &key);
                    }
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
                            brand: spec.brand,
                            protocol: spec.protocol,
                        },
                    );
                }
                Err(_) => {
                    // Transient timeout / sleeping mouse -> keep last known cached level, never zero out.
                    let key = resolve_canonical_key(
                        None,
                        vid,
                        pid,
                        spec.brand,
                        spec.protocol,
                        spec.connection,
                        remembered.as_deref(),
                        &sibling_refs,
                        &self.cache,
                    );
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
                            brand: spec.brand,
                            protocol: spec.protocol,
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
        let lang = self.settings.language;
        let tr = i18n::strings(lang);
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return;
            };
            let is_widget = self.settings.display_mode == DisplayMode::TaskbarWidget;
            let poll_mins = normalize_poll_interval_mins(self.settings.poll_interval_mins);
            let autostart_on = is_autostart_enabled();

            let append_item = |menu, flags, id: usize, text: &str| {
                let wide = i18n::to_wide_null(text);
                let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
            };

            append_item(hmenu, MF_STRING, IDM_REFRESH, tr.menu_refresh);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, None);

            if let Ok(mode_sub) = CreatePopupMenu() {
                append_item(
                    mode_sub,
                    MF_STRING | if is_widget { MF_CHECKED } else { MF_UNCHECKED },
                    IDM_MODE_WIDGET,
                    tr.menu_mode_widget,
                );
                append_item(
                    mode_sub,
                    MF_STRING | if !is_widget { MF_CHECKED } else { MF_UNCHECKED },
                    IDM_MODE_TRAY,
                    tr.menu_mode_tray,
                );
                append_item(hmenu, MF_POPUP, mode_sub.0 as usize, tr.menu_display_mode);
            }

            if let Ok(poll_sub) = CreatePopupMenu() {
                append_item(
                    poll_sub,
                    MF_STRING
                        | if poll_mins == 5 {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_POLL_5,
                    tr.menu_poll_5,
                );
                append_item(
                    poll_sub,
                    MF_STRING
                        | if poll_mins == 10 {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_POLL_10,
                    tr.menu_poll_10,
                );
                append_item(
                    poll_sub,
                    MF_STRING
                        | if poll_mins == 15 {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_POLL_15,
                    tr.menu_poll_15,
                );
                append_item(hmenu, MF_POPUP, poll_sub.0 as usize, tr.menu_poll_interval);
            }

            if let Ok(lang_sub) = CreatePopupMenu() {
                append_item(
                    lang_sub,
                    MF_STRING
                        | if lang == Lang::Zh {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_LANG_ZH,
                    tr.menu_lang_zh,
                );
                append_item(
                    lang_sub,
                    MF_STRING
                        | if lang == Lang::En {
                            MF_CHECKED
                        } else {
                            MF_UNCHECKED
                        },
                    IDM_LANG_EN,
                    tr.menu_lang_en,
                );
                append_item(hmenu, MF_POPUP, lang_sub.0 as usize, tr.menu_language);
            }

            append_item(
                hmenu,
                MF_STRING
                    | if autostart_on {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    },
                IDM_AUTOSTART,
                tr.menu_autostart,
            );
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
        WM_FLYOUT_TOGGLE_LANG => {
            app.set_language(app.settings.language.toggle());
            LRESULT(0)
        }
        WM_FLYOUT_WRITE => {
            app.handle_flyout_write();
            LRESULT(0)
        }
        WM_FLYOUT_WRITE_DONE => {
            let raw = lparam.0 as *mut AsyncWriteResult;
            if !raw.is_null() {
                let res = unsafe { Box::from_raw(raw) };
                if app.flyout_gen == res.flyout_gen
                    && let Some(fh) = app.flyout_hwnd
                    && fh.0 as isize == res.flyout_hwnd_raw
                {
                    apply_card_write_result(fh, &res.device_key, res.result);
                }
            }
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
                let tip = format_tooltip(&app.devices, app.settings.language);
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
                IDM_LANG_ZH => app.set_language(Lang::Zh),
                IDM_LANG_EN => app.set_language(Lang::En),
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
            name: name.into(),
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
