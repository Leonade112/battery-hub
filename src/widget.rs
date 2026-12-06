//! Native Win11 24H2/25H2 taskbar `[🖱️ 86%]` layered widget host.
//!
//! - Creates a layered popup (`WS_POPUP | WS_CLIPSIBLINGS`, `WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE`)
//!   and mounts it into `Shell_TrayWnd` via `SetParent` so DWM/XAML composes it cleanly and fullscreen
//!   games naturally cover the taskbar without any topmost fighting.
//! - Positions vertically centered 5 logical px left of `TrayNotifyWnd`; skips redundant `SetWindowPos`
//!   and repaints whenever `TrayNotifyWnd` has not moved and our child Z-order is intact.
//! - Uses `UpdateLayeredWindow(..., ULW_ALPHA)` for per-pixel alpha transparency, `TrackMouseEvent`
//!   (`TME_LEAVE`) for Win11 rounded hover lift, and native `TOOLTIPS_CLASSW` for multi-device tooltips.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};

use windows::Win32::Foundation::{
    COLORREF, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, NO_ERROR, POINT, RECT, SIZE,
    SetLastError, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC,
    HDC, HGDIOBJ, ReleaseDC, ScreenToClient, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TOOLTIPS_CLASSW, TTF_IDISHWND,
    TTF_SUBCLASS, TTM_ACTIVATE, TTM_ADDTOOLW, TTM_POP, TTM_SETMAXTIPWIDTH, TTM_UPDATETIPTEXTW,
    TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW, WM_MOUSELEAVE,
};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, FindWindowW, GW_HWNDPREV,
    GWL_EXSTYLE, GWL_STYLE, GWLP_USERDATA, GetClientRect, GetWindow, GetWindowLongPtrW,
    GetWindowLongW, GetWindowRect, HWND_TOP, IDC_ARROW, IsWindow, LoadCursorW, MA_NOACTIVATE,
    PostMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SendMessageW, SetParent,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WINDOW_STYLE,
    WM_APP, WM_CONTEXTMENU, WM_DPICHANGED, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NCCREATE, WM_RBUTTONUP, WNDCLASSEXW, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_LAYOUTRTL,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PWSTR, w};

use crate::icon::{IconVisualState, is_taskbar_light_theme};
use crate::settings::WidgetSize;
use crate::widget_render::{WidgetSlot, render_multi_widget_surface, scale_px};

/// Logical pixel gap between our widget's right edge and `TrayNotifyWnd`'s left edge.
pub const TRAY_GAP_LOGICAL_PX: i32 = 5;

/// Custom messages posted from the taskbar widget window to the owning `TrayApp` message window.
pub const WM_WIDGET_HOVER: u32 = WM_APP + 2;
pub const WM_WIDGET_CONTEXTMENU: u32 = WM_APP + 3;
pub const WM_WIDGET_LAYOUT: u32 = WM_APP + 4;
pub const WM_WIDGET_CLICK: u32 = WM_APP + 5;

const WIDGET_CLASS_NAME: windows::core::PCWSTR = w!("BatteryHubTaskbarWidgetClass");
const TTTOOLINFOW_V2_SIZE: u32 = (size_of::<TTTOOLINFOW>() - size_of::<*mut c_void>()) as u32;
static WIDGET_TRACKING: AtomicBool = AtomicBool::new(false);
static WIDGET_LAST_X: AtomicI32 = AtomicI32::new(-1);
static WIDGET_TOOLTIP_HWND: AtomicIsize = AtomicIsize::new(0);

fn pop_and_disable_tooltip_raw(raw: isize) {
    if raw != 0 {
        let tip = HWND(raw as *mut c_void);
        unsafe {
            let _ = SendMessageW(tip, TTM_POP, Some(WPARAM(0)), Some(LPARAM(0)));
            let _ = SendMessageW(tip, TTM_ACTIVATE, Some(WPARAM(0)), Some(LPARAM(0)));
        }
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

struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

/// Computes `(left, top)` in `Shell_TrayWnd` client coordinates for the widget.
#[allow(clippy::too_many_arguments)]
pub fn compute_widget_rect(
    bar_w: i32,
    bar_h: i32,
    tray_left_in_bar: i32,
    tray_right_in_bar: i32,
    widget_w: i32,
    widget_h: i32,
    dpi: u32,
    rtl: bool,
) -> (i32, i32) {
    let gap = scale_px(TRAY_GAP_LOGICAL_PX, dpi).max(2);
    let max_x = (bar_w - widget_w).max(0);
    let desired_x = if rtl {
        tray_right_in_bar + gap
    } else {
        tray_left_in_bar - widget_w - gap
    };
    let left = desired_x.clamp(0, max_x);
    let top = ((bar_h - widget_h) / 2).max(0);
    (left, top)
}

/// Diagnostic snapshot of taskbar widget attachment & placement (printed by `--tray-diag`).
#[derive(Clone, Debug)]
pub struct WidgetDiag {
    pub shell_tray_hwnd: usize,
    pub tray_notify_hwnd: usize,
    pub widget_hwnd: usize,
    pub set_parent_ok: bool,
    pub set_parent_err: u32,
    pub layered_ok: bool,
    pub layered_err: u32,
    pub dpi: u32,
    pub width: i32,
    pub height: i32,
    pub left: i32,
    pub top: i32,
    pub visible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PaintSignature {
    slots: Vec<(String, IconVisualState)>,
    widget_size: WidgetSize,
    dpi: u32,
    bar_h: i32,
    light: bool,
    hovered_slot: Option<usize>,
}

/// Manages the lifecycle, rendering, smart placement, per-slot hover highlight, and native tooltip
/// of the Win11 taskbar layered widget (single `[🖱️ 86%]` or multi-device dual-row capsules).
pub struct TaskbarWidget {
    owner_hwnd: HWND,
    shell_tray: HWND,
    tray_notify: HWND,
    hwnd: HWND,
    tooltip_hwnd: HWND,
    tooltip_cb_size: u32,
    tooltip_suppressed: bool,
    hovered_slot: Option<usize>,
    slot_rects: Vec<(i32, i32)>,
    slot_keys: Vec<String>,
    last_visual: Option<PaintSignature>,
    surface_w: i32,
    surface_h: i32,
    last_place: Option<(i32, i32, i32, i32)>,
    last_tooltip: String,
    pub last_diag: Option<WidgetDiag>,
}

impl TaskbarWidget {
    pub fn new(owner_hwnd: HWND) -> Self {
        Self {
            owner_hwnd,
            shell_tray: HWND::default(),
            tray_notify: HWND::default(),
            hwnd: HWND::default(),
            tooltip_hwnd: HWND::default(),
            tooltip_cb_size: size_of::<TTTOOLINFOW>() as u32,
            tooltip_suppressed: false,
            hovered_slot: None,
            slot_rects: Vec::new(),
            slot_keys: Vec::new(),
            last_visual: None,
            surface_w: 0,
            surface_h: 0,
            last_place: None,
            last_tooltip: String::new(),
            last_diag: None,
        }
    }

    /// Maps a client-space X coordinate inside the widget to the corresponding device slot index.
    pub fn hit_test_slot(&self, x: i32) -> Option<usize> {
        if self.slot_rects.is_empty() {
            return None;
        }
        if let Some(idx) = self
            .slot_rects
            .iter()
            .position(|&(x0, x1)| x >= x0 && x < x1)
        {
            return Some(idx);
        }
        // Cursor on the 2px inter-slot gap: snap to nearest slot so hover stays silky smooth.
        self.slot_rects
            .iter()
            .enumerate()
            .min_by_key(|&(_, &(x0, x1))| {
                if x < x0 {
                    x0 - x
                } else if x >= x1 {
                    x - x1 + 1
                } else {
                    0
                }
            })
            .map(|(idx, _)| idx)
    }

    pub fn set_hover_at(&mut self, inside: bool, x: i32) -> bool {
        let next = if inside && !self.tooltip_suppressed {
            self.hit_test_slot(x).or(Some(0))
        } else {
            None
        };
        if self.hovered_slot != next {
            self.hovered_slot = next;
            true
        } else {
            false
        }
    }

    /// Suppresses or restores the native tooltip (e.g. while a right-click context menu or Flyout
    /// is open so the tooltip never pops over and obscures menu items like "Exit").
    /// Returns `true` when suppressing also cleared an active hover highlight.
    pub fn set_tooltip_suppressed(&mut self, suppress: bool) -> bool {
        self.tooltip_suppressed = suppress;
        if !self.tooltip_hwnd.0.is_null() {
            unsafe {
                if suppress {
                    let _ =
                        SendMessageW(self.tooltip_hwnd, TTM_POP, Some(WPARAM(0)), Some(LPARAM(0)));
                    let _ = SendMessageW(
                        self.tooltip_hwnd,
                        TTM_ACTIVATE,
                        Some(WPARAM(0)),
                        Some(LPARAM(0)),
                    );
                } else {
                    let _ = SendMessageW(
                        self.tooltip_hwnd,
                        TTM_ACTIVATE,
                        Some(WPARAM(1)),
                        Some(LPARAM(0)),
                    );
                }
            }
        }
        if suppress {
            WIDGET_TRACKING.store(false, Ordering::Relaxed);
            WIDGET_LAST_X.store(-1, Ordering::Relaxed);
            self.hovered_slot.take().is_some()
        } else {
            false
        }
    }

    pub fn slot_device_key(&self, idx: usize) -> Option<&str> {
        self.slot_keys.get(idx).map(String::as_str)
    }

    pub fn window_rect(&self) -> Option<RECT> {
        if self.hwnd.0.is_null() {
            return None;
        }
        let mut rc = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rc).ok().map(|_| rc) }
    }

    /// Returns the screen-space anchor rectangle of a specific slot (for focused Flyout placement).
    pub fn slot_window_rect(&self, slot_idx: Option<usize>) -> Option<RECT> {
        let rc = self.window_rect()?;
        let Some(idx) = slot_idx else {
            return Some(rc);
        };
        let Some(&(x0, x1)) = self.slot_rects.get(idx) else {
            return Some(rc);
        };
        Some(RECT {
            left: rc.left + x0,
            top: rc.top,
            right: rc.left + x1,
            bottom: rc.bottom,
        })
    }

    /// Ensures the widget window is created and mounted into the live `Shell_TrayWnd`.
    /// Returns `false` if `Shell_TrayWnd` / `TrayNotifyWnd` cannot be found (caller falls back to tray icon).
    pub fn ensure_attached(&mut self) -> bool {
        unsafe {
            let shell_tray = FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or(HWND::default());
            if shell_tray.0.is_null() {
                self.destroy();
                return false;
            }
            let tray_notify = FindWindowExW(Some(shell_tray), None, w!("TrayNotifyWnd"), None)
                .unwrap_or(HWND::default());
            if tray_notify.0.is_null() {
                self.destroy();
                return false;
            }

            // Require a valid horizontal taskbar.
            let mut bar_rect = RECT::default();
            if GetWindowRect(shell_tray, &mut bar_rect).is_err() {
                self.destroy();
                return false;
            }
            let bar_w = bar_rect.right - bar_rect.left;
            let bar_h = bar_rect.bottom - bar_rect.top;
            if bar_w <= 0 || bar_h <= 0 || bar_h > bar_w {
                self.destroy();
                return false;
            }

            // If Explorer restarted, shell_tray HWND changed -> rebuild child widget cleanly.
            if !self.hwnd.0.is_null()
                && (!IsWindow(Some(self.hwnd)).as_bool() || self.shell_tray != shell_tray)
            {
                self.destroy();
            }

            self.shell_tray = shell_tray;
            self.tray_notify = tray_notify;

            if !self.hwnd.0.is_null() {
                return true;
            }

            register_widget_class();
            let hinst: HINSTANCE = GetModuleHandleW(None)
                .map(HINSTANCE::from)
                .unwrap_or_default();

            // Win11 24H2/25H2 DWM-safe layered widget: WS_POPUP + WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
            // then SetParent into Shell_TrayWnd so fullscreen games naturally cover the taskbar.
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
                WIDGET_CLASS_NAME,
                w!(""),
                WS_POPUP | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst),
                Some(self.owner_hwnd.0 as *const c_void),
            ) else {
                return false;
            };

            SetLastError(NO_ERROR);
            let parent_res = SetParent(hwnd, Some(shell_tray));
            let parent_err = GetLastError().0;
            let set_parent_ok = parent_res.is_ok() || parent_err == 0;
            if !set_parent_ok {
                let _ = DestroyWindow(hwnd);
                self.last_diag = Some(WidgetDiag {
                    shell_tray_hwnd: shell_tray.0 as usize,
                    tray_notify_hwnd: tray_notify.0 as usize,
                    widget_hwnd: 0,
                    set_parent_ok: false,
                    set_parent_err: parent_err,
                    layered_ok: false,
                    layered_err: 0,
                    dpi: 96,
                    width: 0,
                    height: 0,
                    left: 0,
                    top: 0,
                    visible: false,
                });
                return false;
            }

            self.hwnd = hwnd;
            self.hovered_slot = None;
            self.slot_rects.clear();
            self.slot_keys.clear();
            self.last_visual = None;
            self.last_place = None;
            self.last_tooltip.clear();
            self.create_tooltip(hinst);
            true
        }
    }

    fn create_tooltip(&mut self, hinst: HINSTANCE) {
        static INIT_CC: Once = Once::new();
        INIT_CC.call_once(|| unsafe {
            let icc = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_WIN95_CLASSES,
            };
            let _ = InitCommonControlsEx(&icc);
        });

        unsafe {
            let Ok(tip) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                TOOLTIPS_CLASSW,
                None,
                WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
                0,
                0,
                0,
                0,
                Some(self.owner_hwnd),
                None,
                Some(hinst),
                None,
            ) else {
                return;
            };
            let _ = SendMessageW(tip, TTM_SETMAXTIPWIDTH, Some(WPARAM(0)), Some(LPARAM(480)));

            let mut empty = [0u16; 1];
            let mut ti = TTTOOLINFOW {
                cbSize: size_of::<TTTOOLINFOW>() as u32,
                uFlags: TTF_SUBCLASS | TTF_IDISHWND,
                hwnd: self.hwnd,
                uId: self.hwnd.0 as usize,
                lpszText: PWSTR(empty.as_mut_ptr()),
                ..Default::default()
            };
            let added = SendMessageW(
                tip,
                TTM_ADDTOOLW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut ti as *mut TTTOOLINFOW as isize)),
            );
            if added.0 == 0 {
                // Retry with V2 struct size when ComCtl32 v5 is active (no v6 manifest).
                ti.cbSize = TTTOOLINFOW_V2_SIZE;
                let added_v2 = SendMessageW(
                    tip,
                    TTM_ADDTOOLW,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut ti as *mut TTTOOLINFOW as isize)),
                );
                if added_v2.0 != 0 {
                    self.tooltip_cb_size = TTTOOLINFOW_V2_SIZE;
                }
            } else {
                self.tooltip_cb_size = size_of::<TTTOOLINFOW>() as u32;
            }
            self.tooltip_hwnd = tip;
            WIDGET_TOOLTIP_HWND.store(tip.0 as isize, Ordering::Relaxed);
            if self.tooltip_suppressed {
                let _ = SendMessageW(tip, TTM_ACTIVATE, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        }
    }

    pub fn update_tooltip(&mut self, text: &str) {
        if self.tooltip_hwnd.0.is_null() || self.hwnd.0.is_null() || self.last_tooltip == text {
            return;
        }
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ti = TTTOOLINFOW {
            cbSize: self.tooltip_cb_size,
            uFlags: TTF_SUBCLASS | TTF_IDISHWND,
            hwnd: self.hwnd,
            uId: self.hwnd.0 as usize,
            lpszText: PWSTR(wide.as_mut_ptr()),
            ..Default::default()
        };
        unsafe {
            let _ = SendMessageW(
                self.tooltip_hwnd,
                TTM_UPDATETIPTEXTW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut ti as *mut TTTOOLINFOW as isize)),
            );
        }
        self.last_tooltip.clear();
        self.last_tooltip.push_str(text);
    }

    fn make_paint_signature(
        slots: &[WidgetSlot],
        widget_size: WidgetSize,
        dpi: u32,
        bar_h: i32,
        light: bool,
        hovered_slot: Option<usize>,
    ) -> PaintSignature {
        let clamped_hover = hovered_slot.filter(|&i| i < slots.len().max(1));
        PaintSignature {
            slots: slots
                .iter()
                .map(|s| (s.short_name.clone(), s.visual))
                .collect(),
            widget_size,
            dpi,
            bar_h,
            light,
            hovered_slot: clamped_hover,
        }
    }

    /// Updates layered pixels (only when visual/size/DPI/theme/hover changed) and places the widget
    /// next to `TrayNotifyWnd` (only when geometry changed or Z-order became covered).
    /// Returns `true` if the taskbar widget is healthy and visible on screen.
    pub fn sync_slots(
        &mut self,
        slots: &[WidgetSlot],
        widget_size: WidgetSize,
        default_tooltip: &str,
        force_repaint: bool,
    ) -> bool {
        if !self.ensure_attached() {
            return false;
        }

        let (dpi, bar_w, bar_h) = unsafe {
            let d = GetDpiForWindow(self.shell_tray);
            let dpi = if d > 0 { d } else { GetDpiForSystem().max(96) };
            let mut client = RECT::default();
            let _ = GetClientRect(self.shell_tray, &mut client);
            (dpi, client.right - client.left, client.bottom - client.top)
        };
        if bar_w <= 0 || bar_h <= 0 {
            return false;
        }

        if let Some(h) = self.hovered_slot
            && h >= slots.len().max(1)
        {
            self.hovered_slot = None;
        }

        let light = is_taskbar_light_theme();
        let paint_key =
            Self::make_paint_signature(slots, widget_size, dpi, bar_h, light, self.hovered_slot);
        let mut layered_ok = true;
        let mut layered_err = 0u32;

        if force_repaint || self.last_visual.as_ref() != Some(&paint_key) || self.surface_w <= 0 {
            let surface = render_multi_widget_surface(
                slots,
                widget_size,
                dpi,
                bar_h,
                light,
                self.hovered_slot,
            );
            let (ok, err) =
                self.upload_layered_surface(&surface.bgra, surface.width, surface.height);
            layered_ok = ok;
            layered_err = err;
            if ok {
                self.surface_w = surface.width;
                self.surface_h = surface.height;
                self.slot_rects = surface.slot_rects;
                self.slot_keys = slots.iter().map(|s| s.device_key.clone()).collect();
                self.last_visual = Some(paint_key);
            } else {
                return false;
            }
        } else {
            self.slot_keys = slots.iter().map(|s| s.device_key.clone()).collect();
        }

        let active_tip = self
            .hovered_slot
            .and_then(|idx| slots.get(idx))
            .map(|s| s.tooltip.as_str())
            .unwrap_or(default_tooltip);
        self.update_tooltip(active_tip);
        self.reposition(dpi, bar_w, bar_h, layered_ok, layered_err)
    }

    fn upload_layered_surface(&self, bgra: &[u32], width: i32, height: i32) -> (bool, u32) {
        if self.hwnd.0.is_null() || width <= 0 || height <= 0 {
            return (false, 0);
        }
        unsafe {
            let screen = ScreenDc(GetDC(None));
            if screen.0.0.is_null() {
                return (false, GetLastError().0);
            }
            let mem = OwnedDc(CreateCompatibleDC(Some(screen.0)));
            if mem.0.0.is_null() {
                return (false, GetLastError().0);
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(mem.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                return (false, GetLastError().0);
            };
            let _bmp_guard = OwnedGdiObj(HGDIOBJ(bmp.0));
            if bits.is_null() {
                return (false, GetLastError().0);
            }

            let dst = std::slice::from_raw_parts_mut(bits as *mut u32, (width * height) as usize);
            dst.copy_from_slice(bgra);
            let _ = GdiFlush();

            let old = SelectObject(mem.0, HGDIOBJ(bmp.0));
            let sz = SIZE {
                cx: width,
                cy: height,
            };
            let src = POINT { x: 0, y: 0 };
            let bf = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            SetLastError(NO_ERROR);
            let res = UpdateLayeredWindow(
                self.hwnd,
                Some(screen.0),
                None,
                Some(&sz),
                Some(mem.0),
                Some(&src),
                COLORREF(0),
                Some(&bf),
                ULW_ALPHA,
            );
            let err = GetLastError().0;
            SelectObject(mem.0, old);
            (res.is_ok(), if res.is_ok() { 0 } else { err })
        }
    }

    fn reposition(
        &mut self,
        dpi: u32,
        bar_w: i32,
        bar_h: i32,
        layered_ok: bool,
        layered_err: u32,
    ) -> bool {
        if self.hwnd.0.is_null() || self.surface_w <= 0 || self.surface_h <= 0 {
            return false;
        }
        unsafe {
            if !IsWindow(Some(self.tray_notify)).as_bool() {
                self.tray_notify =
                    FindWindowExW(Some(self.shell_tray), None, w!("TrayNotifyWnd"), None)
                        .unwrap_or(HWND::default());
            }
            if self.tray_notify.0.is_null() {
                return false;
            }
            let mut tr = RECT::default();
            if GetWindowRect(self.tray_notify, &mut tr).is_err() || tr.right <= tr.left {
                return false;
            }
            let mut tl = POINT {
                x: tr.left,
                y: tr.top,
            };
            let mut br = POINT {
                x: tr.right,
                y: tr.bottom,
            };
            let _ = ScreenToClient(self.shell_tray, &mut tl);
            let _ = ScreenToClient(self.shell_tray, &mut br);

            let rtl =
                (GetWindowLongW(self.shell_tray, GWL_EXSTYLE) as u32 & WS_EX_LAYOUTRTL.0) != 0;
            let (left, top) = compute_widget_rect(
                bar_w,
                bar_h,
                tl.x,
                br.x,
                self.surface_w,
                self.surface_h,
                dpi,
                rtl,
            );

            let is_shown = (GetWindowLongW(self.hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0) != 0;
            let covered = GetWindow(self.hwnd, GW_HWNDPREV)
                .map(|prev| !prev.0.is_null())
                .unwrap_or(false);
            let want_place = (left, top, self.surface_w, self.surface_h);

            if !is_shown || covered || self.last_place != Some(want_place) {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOP),
                    left,
                    top,
                    self.surface_w,
                    self.surface_h,
                    SWP_NOACTIVATE,
                );
                if !is_shown {
                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                }
                self.last_place = Some(want_place);
            }

            let visible_now = (GetWindowLongW(self.hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0) != 0;
            self.last_diag = Some(WidgetDiag {
                shell_tray_hwnd: self.shell_tray.0 as usize,
                tray_notify_hwnd: self.tray_notify.0 as usize,
                widget_hwnd: self.hwnd.0 as usize,
                set_parent_ok: true,
                set_parent_err: 0,
                layered_ok,
                layered_err,
                dpi,
                width: self.surface_w,
                height: self.surface_h,
                left,
                top,
                visible: visible_now,
            });
            true
        }
    }

    /// Lightweight geometry check (called periodically or on layout broadcasts): does ZERO work
    /// unless `TrayNotifyWnd` moved, Explorer restarted, DPI changed, or Z-order was covered.
    pub fn check_layout(
        &mut self,
        slots: &[WidgetSlot],
        widget_size: WidgetSize,
        default_tooltip: &str,
    ) -> bool {
        if self.hwnd.0.is_null() {
            return self.sync_slots(slots, widget_size, default_tooltip, true);
        }
        unsafe {
            let live_tray = FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or(HWND::default());
            if live_tray.0.is_null()
                || live_tray != self.shell_tray
                || !IsWindow(Some(self.hwnd)).as_bool()
            {
                return self.sync_slots(slots, widget_size, default_tooltip, true);
            }
            let d = GetDpiForWindow(self.shell_tray);
            let dpi = if d > 0 { d } else { GetDpiForSystem().max(96) };
            let mut client = RECT::default();
            let _ = GetClientRect(self.shell_tray, &mut client);
            let bar_w = client.right - client.left;
            let bar_h = client.bottom - client.top;
            let light = is_taskbar_light_theme();
            let paint_key = Self::make_paint_signature(
                slots,
                widget_size,
                dpi,
                bar_h,
                light,
                self.hovered_slot,
            );
            if self.last_visual.as_ref() != Some(&paint_key) {
                return self.sync_slots(slots, widget_size, default_tooltip, false);
            }
            self.reposition(dpi, bar_w, bar_h, true, 0)
        }
    }

    pub fn destroy(&mut self) {
        unsafe {
            if !self.tooltip_hwnd.0.is_null() {
                let _ = DestroyWindow(self.tooltip_hwnd);
                self.tooltip_hwnd = HWND::default();
            }
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
        WIDGET_TRACKING.store(false, Ordering::Relaxed);
        WIDGET_LAST_X.store(-1, Ordering::Relaxed);
        WIDGET_TOOLTIP_HWND.store(0, Ordering::Relaxed);
        self.shell_tray = HWND::default();
        self.tray_notify = HWND::default();
        self.hovered_slot = None;
        self.slot_rects.clear();
        self.slot_keys.clear();
        self.last_visual = None;
        self.surface_w = 0;
        self.surface_h = 0;
        self.last_place = None;
        self.last_tooltip.clear();
    }
}

impl Drop for TaskbarWidget {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn register_widget_class() {
    static REG: Once = Once::new();
    REG.call_once(|| unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)
            .map(HINSTANCE::from)
            .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(widget_wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: WIDGET_CLASS_NAME,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn widget_wndproc(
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

    let owner_raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    let owner = HWND(owner_raw as *mut c_void);

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let first = !WIDGET_TRACKING.swap(true, Ordering::Relaxed);
            if first {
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
            let prev_x = WIDGET_LAST_X.swap(x, Ordering::Relaxed);
            if (first || prev_x != x) && !owner.0.is_null() {
                unsafe {
                    let _ =
                        PostMessageW(Some(owner), WM_WIDGET_HOVER, WPARAM(1), LPARAM(x as isize));
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            WIDGET_TRACKING.store(false, Ordering::Relaxed);
            WIDGET_LAST_X.store(-1, Ordering::Relaxed);
            if !owner.0.is_null() {
                unsafe {
                    let _ = PostMessageW(Some(owner), WM_WIDGET_HOVER, WPARAM(0), LPARAM(-1));
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            pop_and_disable_tooltip_raw(WIDGET_TOOLTIP_HWND.load(Ordering::Relaxed));
            WIDGET_TRACKING.store(false, Ordering::Relaxed);
            WIDGET_LAST_X.store(-1, Ordering::Relaxed);
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            if !owner.0.is_null() {
                unsafe {
                    let _ =
                        PostMessageW(Some(owner), WM_WIDGET_CLICK, WPARAM(0), LPARAM(x as isize));
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP | WM_CONTEXTMENU => {
            pop_and_disable_tooltip_raw(WIDGET_TOOLTIP_HWND.load(Ordering::Relaxed));
            WIDGET_TRACKING.store(false, Ordering::Relaxed);
            WIDGET_LAST_X.store(-1, Ordering::Relaxed);
            if !owner.0.is_null() {
                unsafe {
                    let _ = PostMessageW(Some(owner), WM_WIDGET_CONTEXTMENU, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if !owner.0.is_null() {
                unsafe {
                    let _ = PostMessageW(Some(owner), WM_WIDGET_LAYOUT, WPARAM(0), LPARAM(0));
                }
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
    fn positions_widget_left_of_tray_notify_vertically_centered() {
        // 1920x48 taskbar @ 96 DPI, TrayNotifyWnd starts at x=1680, widget 56x40, gap=5
        // Expected x = 1680 - 56 - 5 = 1619, y = (48 - 40) / 2 = 4
        assert_eq!(
            compute_widget_rect(1920, 48, 1680, 1920, 56, 40, 96, false),
            (1619, 4)
        );

        // 2560x72 taskbar @ 150% DPI (144), TrayNotifyWnd starts at x=2200, widget 88x60, gap=8
        // Expected x = 2200 - 88 - 8 = 2104, y = (72 - 60) / 2 = 6
        assert_eq!(
            compute_widget_rect(2560, 72, 2200, 2560, 88, 60, 144, false),
            (2104, 6)
        );

        // Clamps safely to 0 if TrayNotifyWnd reports unexpected tiny x
        assert_eq!(
            compute_widget_rect(1920, 48, 20, 200, 56, 40, 96, false),
            (0, 4)
        );

        // RTL taskbar sits to the right of TrayNotifyWnd
        assert_eq!(
            compute_widget_rect(1920, 48, 0, 240, 56, 40, 96, true),
            (245, 4)
        );
    }
}
