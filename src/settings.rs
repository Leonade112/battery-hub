//! Minimal plain-text user settings (`settings.txt`, zero serde/JSON) + HKCU autostart helper.
//!
//! Stores display mode (`widget` | `tray`), poll interval (`5` | `10` | `15` minutes), and UI
//! language (`zh` | `en`).
//! Autostart writes strictly to `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` so the app
//! launches with normal desktop user privileges (zero UAC/UIPI elevation conflicts).

use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::w;

use crate::i18n::Lang;

/// Supported background polling intervals in minutes.
pub const DEFAULT_POLL_INTERVAL_MINS: u32 = 10;

/// Visual display mode chosen by the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMode {
    /// Default: native Win11 taskbar `[🖱️ 86%]` layered widget (falls back to tray icon if unavailable).
    #[default]
    TaskbarWidget,
    /// Stage 2 classic 1-slot taskbar notification area digit icon only.
    TrayIconOnly,
}

/// Normalizes a poll interval in minutes to one of the supported presets (`5`, `10`, `15`).
pub const fn normalize_poll_interval_mins(mins: u32) -> u32 {
    match mins {
        5 | 10 | 15 => mins,
        _ => DEFAULT_POLL_INTERVAL_MINS,
    }
}

/// Taskbar dual-row widget size tier chosen by the user (`widget_size=compact|standard|large`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WidgetSize {
    /// Space-saving dual-row micro-capsule (~46 logical px per device).
    Compact,
    /// Balanced default dual-row capsule (~60 logical px per device).
    #[default]
    Standard,
    /// Prominent, roomy dual-row capsule (~74 logical px per device) with 2px progress bar.
    Large,
}

impl WidgetSize {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Large => "large",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" | "small" | "sm" => Some(Self::Compact),
            "standard" | "normal" | "medium" | "default" => Some(Self::Standard),
            "large" | "big" | "lg" => Some(Self::Large),
            _ => None,
        }
    }
}

/// Persisted user settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppSettings {
    pub display_mode: DisplayMode,
    pub widget_size: WidgetSize,
    pub poll_interval_mins: u32,
    pub language: Lang,
    /// Whether sleeping / disconnected-mouse receivers stay visible in taskbar widget & multi-tray.
    pub show_sleeping_in_taskbar: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self::default_with_lang(Lang::Zh)
    }
}

impl AppSettings {
    pub const fn default_with_lang(language: Lang) -> Self {
        Self {
            display_mode: DisplayMode::TaskbarWidget,
            widget_size: WidgetSize::Standard,
            poll_interval_mins: DEFAULT_POLL_INTERVAL_MINS,
            language,
            show_sleeping_in_taskbar: true,
        }
    }

    pub const fn poll_interval_ms(self) -> u32 {
        normalize_poll_interval_mins(self.poll_interval_mins) * 60 * 1000
    }

    #[cfg(test)]
    pub fn parse_str(content: &str) -> Self {
        Self::parse_str_with_default(content, Lang::Zh)
    }

    pub fn parse_str_with_default(content: &str, default_lang: Lang) -> Self {
        let mut settings = Self::default_with_lang(default_lang);
        let cleaned = content.strip_prefix('\u{FEFF}').unwrap_or(content);
        for raw_line in cleaned.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            if key.eq_ignore_ascii_case("display_mode") {
                match v.trim().to_ascii_lowercase().as_str() {
                    "tray" | "tray_only" | "trayicon" => {
                        settings.display_mode = DisplayMode::TrayIconOnly;
                    }
                    "widget" | "taskbar" | "taskbar_widget" => {
                        settings.display_mode = DisplayMode::TaskbarWidget;
                    }
                    _ => {}
                }
            } else if key.eq_ignore_ascii_case("widget_size")
                && let Some(sz) = WidgetSize::parse(v)
            {
                settings.widget_size = sz;
            } else if key.eq_ignore_ascii_case("poll_interval_mins")
                && let Ok(mins) = v.trim().parse::<u32>()
            {
                settings.poll_interval_mins = normalize_poll_interval_mins(mins);
            } else if (key.eq_ignore_ascii_case("language") || key.eq_ignore_ascii_case("lang"))
                && let Some(lang) = Lang::parse(v)
            {
                settings.language = lang;
            } else if key.eq_ignore_ascii_case("show_sleeping_in_taskbar")
                || key.eq_ignore_ascii_case("show_sleeping")
            {
                match v.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => settings.show_sleeping_in_taskbar = true,
                    "0" | "false" | "no" | "off" => settings.show_sleeping_in_taskbar = false,
                    _ => {}
                }
            }
        }
        settings
    }

    pub fn serialize(&self) -> String {
        let mode = match self.display_mode {
            DisplayMode::TaskbarWidget => "widget",
            DisplayMode::TrayIconOnly => "tray",
        };
        let sz = self.widget_size.code();
        let mins = normalize_poll_interval_mins(self.poll_interval_mins);
        let lang = self.language.code();
        let show_sleep = u8::from(self.show_sleeping_in_taskbar);
        format!(
            "# battery_hub settings (display_mode=widget|tray, widget_size=compact|standard|large, poll_interval_mins=5|10|15, language=zh|en, show_sleeping_in_taskbar=1|0)\ndisplay_mode={mode}\nwidget_size={sz}\npoll_interval_mins={mins}\nlanguage={lang}\nshow_sleeping_in_taskbar={show_sleep}\n"
        )
    }

    pub fn load_file(path: &Path) -> Self {
        let sys_lang = Lang::detect_system();
        match fs::read_to_string(path) {
            Ok(text) => Self::parse_str_with_default(&text, sys_lang),
            Err(_) => Self::default_with_lang(sys_lang),
        }
    }

    pub fn save_file(&self, path: &Path) -> bool {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if fs::write(path, self.serialize()).is_ok() {
            return true;
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let fb = PathBuf::from(local)
                .join("battery_hub")
                .join("settings.txt");
            if fb != path {
                if let Some(parent) = fb.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                return fs::write(fb, self.serialize()).is_ok();
            }
        }
        false
    }
}

/// Resolves default path for `settings.txt` next to the executable (with %LOCALAPPDATA% fallback).
pub fn default_settings_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("settings.txt");
        if candidate.exists() {
            return candidate;
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let fb = PathBuf::from(local)
                .join("battery_hub")
                .join("settings.txt");
            if fb.exists() {
                return fb;
            }
        }
        return candidate;
    }
    PathBuf::from("settings.txt")
}

/// Formats a quoted HKCU Run command string for `exe_path`.
pub fn format_autostart_command(exe_path: &Path) -> String {
    format!("\"{}\"", exe_path.display())
}

/// Returns `true` if `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\BatteryHub` is set.
pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut size = 0u32;
        let ok = RegGetValueW(
            hkey,
            None,
            w!("BatteryHub"),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && size > 2
    }
}

/// Enables or disables desktop-user autostart via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_autostart_enabled(enable: bool) -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }

        let ok = if enable {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format_autostart_command(&exe);
                let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
                RegSetValueExW(hkey, w!("BatteryHub"), Some(0), REG_SZ, Some(bytes)).is_ok()
            } else {
                false
            }
        } else {
            let err = RegDeleteValueW(hkey, w!("BatteryHub"));
            err.is_ok() || err == ERROR_FILE_NOT_FOUND
        };

        let _ = RegCloseKey(hkey);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_serializes_display_mode_poll_interval_and_language() {
        let def = AppSettings::parse_str("");
        assert_eq!(def.display_mode, DisplayMode::TaskbarWidget);
        assert_eq!(def.widget_size, WidgetSize::Standard);
        assert_eq!(def.poll_interval_mins, 10);
        assert_eq!(def.language, Lang::Zh);
        assert!(def.show_sleeping_in_taskbar);
        assert_eq!(def.poll_interval_ms(), 600_000);

        // Falls back to supplied system-detected default when `language=` is absent
        let def_en = AppSettings::parse_str_with_default("display_mode=widget\n", Lang::En);
        assert_eq!(def_en.language, Lang::En);
        assert_eq!(def_en.widget_size, WidgetSize::Standard);
        assert!(def_en.show_sleeping_in_taskbar);

        let custom = AppSettings {
            display_mode: DisplayMode::TrayIconOnly,
            widget_size: WidgetSize::Large,
            poll_interval_mins: 5,
            language: Lang::En,
            show_sleeping_in_taskbar: false,
        };
        let s = custom.serialize();
        let roundtrip = AppSettings::parse_str(&s);
        assert_eq!(roundtrip, custom);
        assert_eq!(roundtrip.poll_interval_ms(), 300_000);

        let raw = "\u{FEFF}# comment\n\ndisplay_mode = TRAY\nwidget_size = compact\npoll_interval_mins = 15\nlanguage = EN-US\nshow_sleeping_in_taskbar = false\n";
        let p = AppSettings::parse_str(raw);
        assert_eq!(p.display_mode, DisplayMode::TrayIconOnly);
        assert_eq!(p.widget_size, WidgetSize::Compact);
        assert_eq!(p.poll_interval_mins, 15);
        assert_eq!(p.language, Lang::En);
        assert!(!p.show_sleeping_in_taskbar);
        assert_eq!(p.poll_interval_ms(), 900_000);

        // Unsupported poll interval / language / widget_size safely falls back
        let bad = AppSettings::parse_str_with_default(
            "widget_size=huge\npoll_interval_mins=99\nlanguage=unknown\n",
            Lang::En,
        );
        assert_eq!(bad.widget_size, WidgetSize::Standard);
        assert_eq!(bad.poll_interval_mins, 10);
        assert_eq!(bad.language, Lang::En);

        // Quoted HKCU Run command handles spaces safely
        assert_eq!(
            format_autostart_command(Path::new(r"D:\my tools\battery_hub.exe")),
            "\"D:\\my tools\\battery_hub.exe\""
        );
    }
}
