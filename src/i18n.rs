//! Zero-allocation bilingual (Chinese / English) internationalization dictionary.
//!
//! - Stores all UI, tray, flyout, and CLI strings in static `.rdata` tables (zero heap residency,
//!   zero third-party i18n/JSON crates).
//! - Auto-detects the initial language from Windows `GetUserDefaultUILanguage()` when no persisted
//!   preference exists in `settings.txt` (Chinese locales -> `Lang::Zh`, all others -> `Lang::En`).

use windows::Win32::Globalization::GetUserDefaultUILanguage;

/// Supported runtime UI languages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    Zh,
    En,
}

impl Lang {
    /// Canonical persistence code written to `settings.txt` (`zh` | `en`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    /// Toggles between Chinese and English.
    pub const fn toggle(self) -> Self {
        match self {
            Self::Zh => Self::En,
            Self::En => Self::Zh,
        }
    }

    /// Parses a language value from `settings.txt` (case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "zh_cn" | "zh-tw" | "zh_tw" | "zh-hk" | "zh-sg" | "cn" | "chinese" => {
                Some(Self::Zh)
            }
            "en" | "en-us" | "en_us" | "en-gb" | "en_gb" | "english" => Some(Self::En),
            _ => None,
        }
    }

    /// Returns `true` when a Win32 `LANGID` belongs to primary language `LANG_CHINESE` (`0x04`).
    pub const fn is_chinese_lang_id(lang_id: u16) -> bool {
        (lang_id & 0x03FF) == 0x0004
    }

    /// Detects the default language from the current Windows user UI language.
    pub fn detect_system() -> Self {
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        if Self::is_chinese_lang_id(lang_id) {
            Self::Zh
        } else {
            Self::En
        }
    }
}

/// Complete static string table for one language.
pub struct Strings {
    // Connection labels
    pub conn_wireless: &'static str,
    pub conn_wired: &'static str,

    // Flyout connection badges
    pub badge_sleep: &'static str,
    pub badge_charging: &'static str,
    pub badge_wired: &'static str,
    pub badge_wireless: &'static str,

    // Tray tooltip
    pub tooltip_no_device: &'static str,
    pub tooltip_charging: &'static str,
    pub tooltip_sleep: &'static str,

    // Right-click context menu
    pub menu_refresh: &'static str,
    pub menu_display_mode: &'static str,
    pub menu_mode_widget: &'static str,
    pub menu_mode_tray: &'static str,
    pub menu_widget_size: &'static str,
    pub menu_size_compact: &'static str,
    pub menu_size_standard: &'static str,
    pub menu_size_large: &'static str,
    pub menu_preferences: &'static str,
    pub menu_show_sleeping: &'static str,
    pub menu_poll_interval: &'static str,
    pub menu_poll_5: &'static str,
    pub menu_poll_10: &'static str,
    pub menu_poll_15: &'static str,
    pub menu_lang_zh: &'static str,
    pub menu_lang_en: &'static str,
    pub menu_autostart: &'static str,
    pub menu_exit: &'static str,

    // Flyout card & footer
    pub flyout_empty: &'static str,
    pub flyout_sleeping: &'static str,
    pub flyout_loading_driver: &'static str,
    pub flyout_battery_only: &'static str,
    pub flyout_readonly_driverless: &'static str,
    pub flyout_readonly_onboard: &'static str,
    pub flyout_readonly_submodel: &'static str,
    pub flyout_updated_prefix: &'static str,
    pub flyout_refresh_btn: &'static str,
    pub flyout_lang_switch_btn: &'static str,
    pub flyout_back_btn: &'static str,
    pub flyout_settings_language: &'static str,
    pub flyout_settings_autosave: &'static str,

    // Flyout driver parameter keys & sensor flags
    pub param_dpi: &'static str,
    pub param_polling: &'static str,
    pub param_lod: &'static str,
    pub param_sleep: &'static str,
    pub param_debounce: &'static str,
    pub param_turbo_20k: &'static str,
    pub param_sensor: &'static str,
    pub param_firmware: &'static str,
    pub sensor_ms_on: &'static str,
    pub sensor_ms_off: &'static str,
    pub sensor_angle_on: &'static str,
    pub sensor_angle_off: &'static str,
    pub sensor_ripple_on: &'static str,
    pub sensor_ripple_off: &'static str,

    // Sensor performance modes & 20K Turbo labels / hints
    pub perf_mode_lp: &'static str,
    pub perf_mode_standard: &'static str,
    pub perf_mode_high: &'static str,
    pub perf_mode_corded: &'static str,
    pub perf_mode_competitive: &'static str,
    pub perf_mode_extreme: &'static str,
    pub turbo_val_on: &'static str,
    pub turbo_val_off: &'static str,
    pub turbo_pill_on: &'static str,
    pub turbo_pill_off: &'static str,
    pub turbo_hint_20k: &'static str,
    pub turbo_hint_linked: &'static str,
    pub lock_corded_wired: &'static str,
    pub lock_corded_high_poll: &'static str,
    pub lock_corded_20k: &'static str,
    pub lock_corded_poll_20k: &'static str,
    pub lock_corded_multi: &'static str,
    pub lock_unverified: &'static str,
    pub lock_readonly_proto: &'static str,
    pub lock_fw_unsupported: &'static str,

    // Flyout inline parameter editor (accordion pills & feedback)
    pub sensor_pill_ms: &'static str,
    pub sensor_pill_angle: &'static str,
    pub sensor_pill_ripple: &'static str,
    pub flyout_writing: &'static str,
    pub flyout_write_ok: &'static str,
    pub flyout_write_fail: &'static str,
    pub flyout_write_offline: &'static str,

    // CLI usage & common
    pub cli_usage_heading: &'static str,
    pub cli_usage_default: &'static str,
    pub cli_usage_tray_diag: &'static str,
    pub cli_usage_probe: &'static str,
    pub cli_usage_once: &'static str,
    pub cli_usage_set_dry_run: &'static str,
    pub cli_usage_verify_write: &'static str,
    pub cli_usage_help: &'static str,
    pub cli_unknown_args: &'static str,
    pub cli_bool_on: &'static str,
    pub cli_bool_off: &'static str,

    // CLI --probe
    pub probe_none: &'static str,
    pub probe_match_ctrl: &'static str,
    pub probe_other_coll: &'static str,
    pub probe_src_custom: &'static str,
    pub probe_src_builtin: &'static str,
    pub probe_known_vendor_unlisted: &'static str,

    // CLI --once
    pub once_none: &'static str,
    pub once_hint: &'static str,
    pub once_single_iface: &'static str,
    pub once_status_online: &'static str,
    pub once_status_sleeping: &'static str,
    pub once_charging: &'static str,
    pub once_discharging: &'static str,
    pub once_unknown: &'static str,
    pub once_conn_label: &'static str,
    pub once_channel_word: &'static str,
    pub once_status_label: &'static str,
    pub once_battery_label: &'static str,
    pub once_read_failed: &'static str,
    pub once_dpi_label: &'static str,
    pub once_polling_label: &'static str,
    pub once_lod_label: &'static str,
    pub once_sleep_label: &'static str,
    pub once_debounce_label: &'static str,
    pub once_sensor_label: &'static str,
    pub once_perf_label: &'static str,
    pub once_turbo_label: &'static str,
    pub once_raw_perf_label: &'static str,
    pub cli_writable_tag: &'static str,
    pub cli_readonly_tag: &'static str,
    pub once_angle_label: &'static str,
    pub once_ripple_label: &'static str,
    pub once_profile_fw_label: &'static str,
    pub once_driver_label: &'static str,
    pub once_raw_battery_label: &'static str,
    pub once_raw_online_label: &'static str,
    pub once_device_addr_label: &'static str,
    pub once_bibimbap_key_label: &'static str,

    // CLI --tray-diag
    pub diag_banner: &'static str,
    pub diag_exe_path: &'static str,
    pub diag_duplicate_warn: &'static str,
    pub diag_create_win_err: &'static str,
    pub diag_hidden_hwnd: &'static str,
    pub diag_display_mode: &'static str,
    pub diag_initial_widget: &'static str,
    pub diag_tray_fallback: &'static str,
    pub diag_after_poll_widget: &'static str,
    pub diag_after_poll_tray: &'static str,
    pub diag_ready: &'static str,
    pub diag_exited: &'static str,
    pub diag_widget_mode_tag: &'static str,
    pub diag_widget_geom_label: &'static str,
    pub diag_nid_non_hidden: &'static str,
    pub diag_icon_render_label: &'static str,
    pub diag_light_taskbar_word: &'static str,
    pub diag_hicon_check_label: &'static str,
    pub diag_nonzero_alpha_word: &'static str,
    pub diag_fallback_icon_word: &'static str,
    pub diag_hicon_reuse_label: &'static str,
    pub diag_uid_fallback_label: &'static str,
    pub diag_final_result_label: &'static str,
    pub diag_mode_word: &'static str,
    pub diag_current_tooltip_label: &'static str,
}

static ZH_STRINGS: Strings = Strings {
    conn_wireless: "2.4G 无线",
    conn_wired: "有线 USB",

    badge_sleep: "休眠缓存",
    badge_charging: "有线充电",
    badge_wired: "有线",
    badge_wireless: "2.4G",

    tooltip_no_device: "BatteryHub: 未检测到无线鼠标",
    tooltip_charging: "充电",
    tooltip_sleep: "休眠",

    menu_refresh: "立即刷新",
    menu_display_mode: "显示模式",
    menu_mode_widget: "任务栏挂件",
    menu_mode_tray: "仅托盘图标",
    menu_widget_size: "挂件尺寸",
    menu_size_compact: "紧凑",
    menu_size_standard: "标准",
    menu_size_large: "大号",
    menu_preferences: "偏好设置",
    menu_show_sleeping: "显示休眠设备",
    menu_poll_interval: "轮询间隔",
    menu_poll_5: "5 分钟",
    menu_poll_10: "10 分钟",
    menu_poll_15: "15 分钟",
    menu_lang_zh: "简体中文",
    menu_lang_en: "English",
    menu_autostart: "开机自启",
    menu_exit: "退出",

    flyout_empty: "未检测到已连接的白名单无线鼠标",
    flyout_sleeping: "休眠中，唤醒后可查详参",
    flyout_loading_driver: "正在同步鼠标参数…",
    flyout_battery_only: "当前固件仅提供电量监测",
    flyout_readonly_driverless: "无驱硬件 · 仅支持电量与电压监控",
    flyout_readonly_onboard: "板载内存模式 · 参数只读（不切 Host）",
    flyout_readonly_submodel: "当前子型号只读保护 · 仅支持安全监控",
    flyout_updated_prefix: "上次刷新",
    flyout_refresh_btn: "刷新",
    flyout_lang_switch_btn: "English",
    flyout_back_btn: "← 返回",
    flyout_settings_language: "界面语言",
    flyout_settings_autosave: "更改即时生效并自动保存",

    param_dpi: "DPI",
    param_polling: "回报率",
    param_lod: "LOD",
    param_sleep: "休眠",
    param_debounce: "去抖",
    param_turbo_20k: "20K 模式",
    param_sensor: "传感器",
    param_firmware: "固件",
    sensor_ms_on: "MS开",
    sensor_ms_off: "MS关",
    sensor_angle_on: "直线开",
    sensor_angle_off: "直线关",
    sensor_ripple_on: "波纹开",
    sensor_ripple_off: "波纹关",

    perf_mode_lp: "低功耗",
    perf_mode_standard: "标准",
    perf_mode_high: "高性能",
    perf_mode_corded: "极致",
    perf_mode_competitive: "竞技",
    perf_mode_extreme: "狂暴 20K",
    turbo_val_on: "开启 (20K)",
    turbo_val_off: "关闭",
    turbo_pill_on: "开启 (20K)",
    turbo_pill_off: "关闭",
    turbo_hint_20k: "锁定 20,000 FPS 会增加耗电",
    turbo_hint_linked: "锁定 20K FPS 增加耗电 · 自动联动高性能/竞技",
    lock_corded_wired: "有线连接下自动锁定极致 (Corded)",
    lock_corded_high_poll: ">1000 Hz 下自动锁定极致 (Corded)",
    lock_corded_20k: "开启 20K 下自动锁定极致 (Corded)",
    lock_corded_poll_20k: ">1000 Hz 与 20K 自动锁定极致 (Corded)",
    lock_corded_multi: "有线、>1000 Hz 或 20K 自动锁定极致模式",
    lock_unverified: "当前子型号未验证写入，保持安全只读",
    lock_readonly_proto: "当前固件/协议为安全只读模式",
    lock_fw_unsupported: "当前固件未开放此项写入",

    sensor_pill_ms: "MotionSync",
    sensor_pill_angle: "直线修正",
    sensor_pill_ripple: "波纹控制",
    flyout_writing: "应用中…",
    flyout_write_ok: "已保存",
    flyout_write_fail: "写入失败",
    flyout_write_offline: "鼠标离线",

    cli_usage_heading: "用法:",
    cli_usage_default: "  battery_hub                   默认启动系统托盘常驻模式（无黑框，10 分钟防休眠轮询）",
    cli_usage_tray_diag: "  battery_hub --tray-diag       托盘诊断模式（打印 HICON、NIM_ADD、GetLastError 及 GUID/uID 模式）",
    cli_usage_probe: "  battery_hub --probe [--all]   扫描本机自定义 UsagePage (0xFF00~0xFFFF) 及目标鼠标 Vendor HID 通道",
    cli_usage_once: "  battery_hub --once [--raw]    单次采集白名单与 custom_devices.txt 鼠标（--raw 打印逐字节解析）",
    cli_usage_set_dry_run: "  battery_hub --set-dry-run ... 仅打印准备写入的 Hex 报文（不真发），如 polling=2000 perf=high turbo=on",
    cli_usage_verify_write: "  battery_hub --verify-write k=v 真机执行单次写入并逐包打印 TX/RX ACK 与回读确认，如 perf=competitive turbo=on",
    cli_usage_help: "  battery_hub --help            显示此帮助信息",
    cli_unknown_args: "未知参数",
    cli_bool_on: "开启",
    cli_bool_off: "关闭",

    probe_none: "未发现符合条件的 Vendor / 目标鼠标 HID 通道。",
    probe_match_ctrl: "匹配控制通道",
    probe_other_coll: "同设备其他集合",
    probe_src_custom: "自定义",
    probe_src_builtin: "白名单",
    probe_known_vendor_unlisted: " [已知鼠标厂商·未入表PID]",

    once_none: "未检测到已连接的白名单鼠标或接收器。",
    once_hint: "提示：如已插上新设备，请先运行 `battery_hub --probe` 查看 VID/PID，或写入同目录 `custom_devices.txt`。",
    once_single_iface: "单接口",
    once_status_online: "在线",
    once_status_sleeping: "休眠 / 未连接（接收器在线，未主动唤醒鼠标）",
    once_charging: "充电中",
    once_discharging: "未充电（电池供电）",
    once_unknown: "未知",
    once_conn_label: "    连接方式 :",
    once_channel_word: "通道",
    once_status_label: "    在线状态 :",
    once_battery_label: "    电量状态 :",
    once_read_failed: "读取失败",
    once_dpi_label: "    当前 DPI :",
    once_polling_label: "    回报率   :",
    once_lod_label: "    LOD 高度 :",
    once_sleep_label: "    休眠时间 :",
    once_debounce_label: "    按键去抖 :",
    once_sensor_label: "    传感器项 :",
    once_perf_label: "    性能模式 :",
    once_turbo_label: "    20K 模式 :",
    once_raw_perf_label: "    原始性能帧:",
    cli_writable_tag: "可写",
    cli_readonly_tag: "只读",
    once_angle_label: "直线修正",
    once_ripple_label: "波纹控制",
    once_profile_fw_label: "    配置/固件:",
    once_driver_label: "    驱动参数 :",
    once_raw_battery_label: "    原始电量包:",
    once_raw_online_label: "    原始在线包:",
    once_device_addr_label: "    设备地址  :",
    once_bibimbap_key_label: "Bibimbap localStorage 键名",

    diag_banner: "=== BatteryHub 托盘诊断模式 (--tray-diag) ===",
    diag_exe_path: "  当前程序路径           :",
    diag_duplicate_warn: "  [提示] 检测到后台已有另一个 battery_hub.exe 正在运行，诊断将继续注册测试图标（建议先退出旧实例以免 GUID 冲突）。",
    diag_create_win_err: "  [错误] CreateWindowExW 失败",
    diag_hidden_hwnd: "  隐藏消息窗口 HWND      :",
    diag_display_mode: "  当前显示模式 (settings.txt) :",
    diag_initial_widget: "首次挂件挂载",
    diag_tray_fallback: "托盘图标模式/回退 NIM_ADD",
    diag_after_poll_widget: "首次轮询后挂件状态",
    diag_after_poll_tray: "首次轮询后托盘更新",
    diag_ready: "诊断已就绪：请查看任务栏右下角 `[🖱️ 86%]` 挂件或托盘图标；右键菜单可切换模式或选『退出』，按 Ctrl+C 结束诊断。",
    diag_exited: "诊断模式已退出并清理托盘图标。",
    diag_widget_mode_tag: "任务栏挂件模式",
    diag_widget_geom_label: "  尺寸 / 任务栏内坐标 / 可见性   :",
    diag_nid_non_hidden: "非隐藏",
    diag_icon_render_label: "  图标渲染尺寸/主题      :",
    diag_light_taskbar_word: "浅色任务栏",
    diag_hicon_check_label: "  HICON 句柄与像素检查   :",
    diag_nonzero_alpha_word: "非透明像素",
    diag_fallback_icon_word: "回退系统图标",
    diag_hicon_reuse_label: "  HICON 复用句柄         :",
    diag_uid_fallback_label: "  NIM_ADD (hWnd+uID回退) :",
    diag_final_result_label: "  最终结果 / 实际模式    :",
    diag_mode_word: "模式",
    diag_current_tooltip_label: "  当前 Tooltip           :",
};

static EN_STRINGS: Strings = Strings {
    conn_wireless: "2.4G Wireless",
    conn_wired: "Wired USB",

    badge_sleep: "Sleep Cache",
    badge_charging: "Charging",
    badge_wired: "Wired",
    badge_wireless: "2.4G",

    tooltip_no_device: "BatteryHub: No wireless mouse detected",
    tooltip_charging: "Charging",
    tooltip_sleep: "Sleep",

    menu_refresh: "Refresh Now",
    menu_display_mode: "Display Mode",
    menu_mode_widget: "Taskbar Widget",
    menu_mode_tray: "Tray Icon Only",
    menu_widget_size: "Widget Size",
    menu_size_compact: "Compact",
    menu_size_standard: "Standard",
    menu_size_large: "Large",
    menu_preferences: "Preferences",
    menu_show_sleeping: "Show Sleeping Devices",
    menu_poll_interval: "Polling Interval",
    menu_poll_5: "5 min",
    menu_poll_10: "10 min",
    menu_poll_15: "15 min",
    menu_lang_zh: "简体中文",
    menu_lang_en: "English",
    menu_autostart: "Launch at Startup",
    menu_exit: "Exit",

    flyout_empty: "No supported wireless mouse detected",
    flyout_sleeping: "Sleeping — wake mouse to read settings",
    flyout_loading_driver: "Reading mouse parameters…",
    flyout_battery_only: "Battery monitoring only on this firmware",
    flyout_readonly_driverless: "Driverless hardware · Battery & voltage only",
    flyout_readonly_onboard: "Onboard memory mode · Read-only",
    flyout_readonly_submodel: "Read-only sub-model guard · Monitoring only",
    flyout_updated_prefix: "Updated",
    flyout_refresh_btn: "Refresh",
    flyout_lang_switch_btn: "简体中文",
    flyout_back_btn: "← Back",
    flyout_settings_language: "Language",
    flyout_settings_autosave: "Changes apply & save instantly",

    param_dpi: "DPI",
    param_polling: "Polling Rate",
    param_lod: "LOD",
    param_sleep: "Auto Sleep",
    param_debounce: "Debounce",
    param_turbo_20k: "20K Mode",
    param_sensor: "Sensor",
    param_firmware: "Firmware",
    sensor_ms_on: "MS On",
    sensor_ms_off: "MS Off",
    sensor_angle_on: "Angle On",
    sensor_angle_off: "Angle Off",
    sensor_ripple_on: "Ripple On",
    sensor_ripple_off: "Ripple Off",

    perf_mode_lp: "Low Power",
    perf_mode_standard: "Standard",
    perf_mode_high: "High-Speed",
    perf_mode_corded: "Corded",
    perf_mode_competitive: "Competitive",
    perf_mode_extreme: "Extreme 20K",
    turbo_val_on: "On (20K)",
    turbo_val_off: "Off",
    turbo_pill_on: "On (20K)",
    turbo_pill_off: "Off",
    turbo_hint_20k: "Locking 20,000 FPS increases battery drain",
    turbo_hint_linked: "Locking 20K FPS uses more power · Links mode",
    lock_corded_wired: "Locked to Corded in wired mode",
    lock_corded_high_poll: "Locked to Corded above 1000 Hz",
    lock_corded_20k: "Locked to Corded while 20K is on",
    lock_corded_poll_20k: "Locked to Corded (>1000 Hz & 20K)",
    lock_corded_multi: "Locked to Corded (wired, >1kHz, or 20K)",
    lock_unverified: "Read-only: unverified sub-model guard",
    lock_readonly_proto: "Read-only on this firmware / protocol",
    lock_fw_unsupported: "Write not advertised by firmware",

    sensor_pill_ms: "MotionSync",
    sensor_pill_angle: "Angle Snap",
    sensor_pill_ripple: "Ripple",
    flyout_writing: "Applying…",
    flyout_write_ok: "Saved",
    flyout_write_fail: "Write failed",
    flyout_write_offline: "Offline",

    cli_usage_heading: "Usage:",
    cli_usage_default: "  battery_hub                   Start desktop taskbar/tray monitor (no console, 10-min idle-safe poll)",
    cli_usage_tray_diag: "  battery_hub --tray-diag       Tray & widget diagnostics (prints HICON, NIM_ADD, GetLastError, GUID/uID)",
    cli_usage_probe: "  battery_hub --probe [--all]   Scan custom UsagePage (0xFF00~0xFFFF) and target vendor HID interfaces",
    cli_usage_once: "  battery_hub --once [--raw]    One-shot poll of whitelisted & custom_devices.txt mice (--raw for hex decode)",
    cli_usage_set_dry_run: "  battery_hub --set-dry-run ... Print planned write hex frames without sending (e.g. polling=2000 perf=high turbo=on)",
    cli_usage_verify_write: "  battery_hub --verify-write k=v Execute one live write and trace TX/RX ACK + hardware readback (e.g. perf=high turbo=on)",
    cli_usage_help: "  battery_hub --help            Show this help message",
    cli_unknown_args: "Unknown argument(s)",
    cli_bool_on: "On",
    cli_bool_off: "Off",

    probe_none: "No matching vendor / target mouse HID interfaces found.",
    probe_match_ctrl: "Control Channel",
    probe_other_coll: "Other Collection",
    probe_src_custom: "Custom",
    probe_src_builtin: "Built-in",
    probe_known_vendor_unlisted: " [Known Vendor · Unlisted PID]",

    once_none: "No connected whitelisted mouse or receiver detected.",
    once_hint: "Tip: Run `battery_hub --probe` to inspect VID/PID, or add an entry to `custom_devices.txt` next to the exe.",
    once_single_iface: "Single-IF",
    once_status_online: "Online",
    once_status_sleeping: "Sleeping / Disconnected (receiver online; mouse not woken)",
    once_charging: "Charging",
    once_discharging: "Discharging (on battery)",
    once_unknown: "Unknown",
    once_conn_label: "    Connection :",
    once_channel_word: "Channel",
    once_status_label: "    Status     :",
    once_battery_label: "    Battery    :",
    once_read_failed: "Read failed",
    once_dpi_label: "    Active DPI :",
    once_polling_label: "    Polling    :",
    once_lod_label: "    LOD        :",
    once_sleep_label: "    Auto Sleep :",
    once_debounce_label: "    Debounce   :",
    once_sensor_label: "    Sensor     :",
    once_perf_label: "    Perf Mode  :",
    once_turbo_label: "    20K Turbo  :",
    once_raw_perf_label: "    Raw Perf   :",
    cli_writable_tag: "writable",
    cli_readonly_tag: "read-only",
    once_angle_label: "AngleSnap",
    once_ripple_label: "Ripple",
    once_profile_fw_label: "    Profile/FW :",
    once_driver_label: "    Driver Info:",
    once_raw_battery_label: "    Raw Battery:",
    once_raw_online_label: "    Raw Online :",
    once_device_addr_label: "    Device Addr:",
    once_bibimbap_key_label: "Bibimbap localStorage key",

    diag_banner: "=== BatteryHub Tray Diagnostics (--tray-diag) ===",
    diag_exe_path: "  Executable Path        :",
    diag_duplicate_warn: "  [Note] Another battery_hub.exe instance is already running; diagnostics will continue (exit the other instance to avoid GUID conflicts).",
    diag_create_win_err: "  [Error] CreateWindowExW failed",
    diag_hidden_hwnd: "  Hidden Message HWND    :",
    diag_display_mode: "  Display Mode (settings.txt) :",
    diag_initial_widget: "Initial Widget Mount",
    diag_tray_fallback: "Tray Icon / Fallback NIM_ADD",
    diag_after_poll_widget: "Widget State After Initial Poll",
    diag_after_poll_tray: "Tray Update After Initial Poll",
    diag_ready: "Diagnostics ready: check the taskbar `[🖱️ 86%]` widget or tray icon; right-click to switch mode/language or Exit, or press Ctrl+C.",
    diag_exited: "Diagnostics exited and tray resources cleaned up.",
    diag_widget_mode_tag: "Taskbar Widget Mode",
    diag_widget_geom_label: "  Size / Bar Coords / Visible    :",
    diag_nid_non_hidden: "visible",
    diag_icon_render_label: "  Icon Size / Theme      :",
    diag_light_taskbar_word: "light_taskbar",
    diag_hicon_check_label: "  HICON & Pixel Check    :",
    diag_nonzero_alpha_word: "opaque_px",
    diag_fallback_icon_word: "fallback_icon",
    diag_hicon_reuse_label: "  Reused HICON Handle    :",
    diag_uid_fallback_label: "  NIM_ADD (hWnd+uID)     :",
    diag_final_result_label: "  Result / Active Mode   :",
    diag_mode_word: "mode",
    diag_current_tooltip_label: "  Current Tooltip        :",
};

/// Returns the static string table for `lang`.
pub const fn strings(lang: Lang) -> &'static Strings {
    match lang {
        Lang::Zh => &ZH_STRINGS,
        Lang::En => &EN_STRINGS,
    }
}

/// Static zero-heap display label for `SensorMode` (shared by Flyout grid, pills, and CLI).
pub const fn sensor_mode_label(mode: crate::protocol::SensorMode, lang: Lang) -> &'static str {
    let tr = strings(lang);
    match mode {
        crate::protocol::SensorMode::LowPower => tr.perf_mode_lp,
        crate::protocol::SensorMode::Standard => tr.perf_mode_standard,
        crate::protocol::SensorMode::HighSpeed => tr.perf_mode_high,
        crate::protocol::SensorMode::Corded => tr.perf_mode_corded,
        crate::protocol::SensorMode::Competitive => tr.perf_mode_competitive,
        crate::protocol::SensorMode::Extreme => tr.perf_mode_extreme,
    }
}

/// Static zero-heap display label for `PerfLockReason`.
pub const fn perf_lock_hint(reason: crate::protocol::PerfLockReason, lang: Lang) -> &'static str {
    let tr = strings(lang);
    match reason {
        crate::protocol::PerfLockReason::AutoCorded {
            wired: true,
            high_poll: false,
            turbo_20k: false,
        } => tr.lock_corded_wired,
        crate::protocol::PerfLockReason::AutoCorded {
            wired: false,
            high_poll: true,
            turbo_20k: false,
        } => tr.lock_corded_high_poll,
        crate::protocol::PerfLockReason::AutoCorded {
            wired: false,
            high_poll: false,
            turbo_20k: true,
        } => tr.lock_corded_20k,
        crate::protocol::PerfLockReason::AutoCorded {
            wired: false,
            high_poll: true,
            turbo_20k: true,
        } => tr.lock_corded_poll_20k,
        crate::protocol::PerfLockReason::AutoCorded { .. } => tr.lock_corded_multi,
        crate::protocol::PerfLockReason::UnverifiedModel => tr.lock_unverified,
        crate::protocol::PerfLockReason::ReadOnlyProtocol => tr.lock_readonly_proto,
        crate::protocol::PerfLockReason::FirmwareUnsupported => tr.lock_fw_unsupported,
    }
}

/// Encodes a Rust string into a NUL-terminated UTF-16 buffer for Win32 `PCWSTR` APIs.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Ultra-compact pill label for auto-sleep presets (`10s`, `30s`, `1m`, `5m`, `10m`, `30m`).
pub fn format_sleep_pill(secs: u16) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Compact auto-sleep duration for the flyout card (`5 分钟` / `5 min`, `30 秒` / `30 s`).
pub fn format_sleep_compact(secs: u16, lang: Lang) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        match lang {
            Lang::Zh => format!("{} 分钟", secs / 60),
            Lang::En => format!("{} min", secs / 60),
        }
    } else {
        match lang {
            Lang::Zh => format!("{secs} 秒"),
            Lang::En => format!("{secs} s"),
        }
    }
}

/// Detailed auto-sleep duration for CLI `--once` (`5 分钟 (300s)` / `5 min (300s)`).
pub fn format_sleep_cli(secs: u16, lang: Lang) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        match lang {
            Lang::Zh => format!("{} 分钟 ({secs}s)", secs / 60),
            Lang::En => format!("{} min ({secs}s)", secs / 60),
        }
    } else {
        format_sleep_compact(secs, lang)
    }
}

/// Compact DPI value for the flyout card (`1600 (第 2/4 档)` / `1600 (Stage 2/4)`).
pub fn format_dpi_compact(dpi: u32, stage: Option<u8>, total: Option<usize>, lang: Lang) -> String {
    match (stage, total) {
        (Some(s), Some(t)) => match lang {
            Lang::Zh => format!("{dpi} (第 {s}/{t} 档)"),
            Lang::En => format!("{dpi} (Stage {s}/{t})"),
        },
        (Some(s), None) => match lang {
            Lang::Zh => format!("{dpi} (第 {s} 档)"),
            Lang::En => format!("{dpi} (Stage {s})"),
        },
        _ => dpi.to_string(),
    }
}

/// Detailed DPI string for CLI `--once`.
pub fn format_dpi_cli(dpi: u32, stage: Option<u8>, all: Option<&[u32]>, lang: Lang) -> String {
    match (stage, all) {
        (Some(s), Some(stages)) => {
            let list = stages
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(" / ");
            match lang {
                Lang::Zh => format!("{dpi} DPI（第 {s}/{} 档：[{list}]）", stages.len()),
                Lang::En => format!("{dpi} DPI (Stage {s}/{}: [{list}])", stages.len()),
            }
        }
        _ => format!("{dpi} DPI"),
    }
}

/// Footer last-updated timestamp (`上次刷新 23:55` / `Updated 23:55`).
pub fn format_last_updated(hhmm: &str, lang: Lang) -> String {
    format!("{} {hhmm}", strings(lang).flyout_updated_prefix)
}

/// Firmware display string for CLI `--once`.
pub fn format_firmware_cli(mouse: Option<&str>, dongle: Option<&str>, lang: Lang) -> String {
    match (mouse, dongle, lang) {
        (Some(m), Some(d), Lang::Zh) => format!("鼠标 {m} / 接收器 {d}"),
        (Some(m), None, Lang::Zh) => format!("鼠标 {m}"),
        (None, Some(d), Lang::Zh) => format!("接收器 {d}"),
        (Some(m), Some(d), Lang::En) => format!("Mouse {m} / Dongle {d}"),
        (Some(m), None, Lang::En) => format!("Mouse {m}"),
        (None, Some(d), Lang::En) => format!("Dongle {d}"),
        (None, None, _) => "N/A".to_string(),
    }
}

/// Cached percentage string for CLI `--once` when a mouse is sleeping.
pub fn format_cached_percent_cli(pct: Option<u8>, lang: Lang) -> String {
    match (pct, lang) {
        (Some(p), Lang::Zh) => format!("上次缓存 {p}%"),
        (Some(p), Lang::En) => format!("Cached {p}%"),
        (None, _) => "N/A".to_string(),
    }
}

/// Banner for CLI `--probe`.
pub fn format_probe_banner(
    show_all: bool,
    total: usize,
    matched: usize,
    custom: usize,
    lang: Lang,
) -> String {
    let all_flag = if show_all { " --all" } else { "" };
    match lang {
        Lang::Zh => format!(
            "=== HID 通道探测 (--probe{all_flag})：共扫描 {total} 个集合，匹配 {matched} 个（外置自定义设备 {custom} 条）==="
        ),
        Lang::En => format!(
            "=== HID Interface Probe (--probe{all_flag}): scanned {total} collections, matched {matched} ({custom} custom entries) ==="
        ),
    }
}

/// Banner for CLI `--once`.
pub fn format_once_banner(verbose_raw: bool, count: usize, lang: Lang) -> String {
    let raw_flag = if verbose_raw { " --raw" } else { "" };
    match lang {
        Lang::Zh => {
            format!("=== 白名单无线鼠标单次采集 (--once{raw_flag})：发现 {count} 台设备 ===")
        }
        Lang::En => format!(
            "=== One-Shot Wireless Mouse Poll (--once{raw_flag}): found {count} device(s) ==="
        ),
    }
}

/// Detailed battery line for CLI `--once` when online.
pub fn format_once_battery_detail(
    shown: &str,
    raw_pct: &str,
    voltage_pct: Option<u8>,
    charging: Option<bool>,
    voltage_mv: Option<u16>,
    lang: Lang,
) -> String {
    let tr = strings(lang);
    let chg = match charging {
        Some(true) => tr.once_charging,
        Some(false) => tr.once_discharging,
        None => tr.once_unknown,
    };
    match lang {
        Lang::Zh => {
            let curve = voltage_pct
                .map(|vp| format!(", 电压曲线={vp}%"))
                .unwrap_or_default();
            let mv = voltage_mv
                .map(|v| format!(" | 电压: {v} mV"))
                .unwrap_or_default();
            format!("{shown}（平滑显示；固件Byte6={raw_pct}{curve}）| {chg}{mv}")
        }
        Lang::En => {
            let curve = voltage_pct
                .map(|vp| format!(", curve={vp}%"))
                .unwrap_or_default();
            let mv = voltage_mv
                .map(|v| format!(" | Voltage: {v} mV"))
                .unwrap_or_default();
            format!("{shown} (smoothed; FW Byte6={raw_pct}{curve}) | {chg}{mv}")
        }
    }
}

/// Detailed CompX 17-byte raw breakdown line for CLI `--once --raw`.
pub fn format_compx_raw_breakdown(slice: &[u8], tail_hex: &str, lang: Lang) -> String {
    let mv = u16::from_be_bytes([slice[8], slice[9]]);
    match lang {
        Lang::Zh => format!(
            "              └─ [0]ID=0x{:02X} [1]Cmd=0x{:02X} [2]St=0x{:02X} [5]Len={} | [6]固件%={}(0x{:02X}) [7]充电={} [8..9]电压={}mV(0x{:02X}{:02X}) | [10..15]={tail_hex} | [16]Sum=0x{:02X}",
            slice[0],
            slice[1],
            slice[2],
            slice[5],
            slice[6],
            slice[6],
            slice[7],
            mv,
            slice[8],
            slice[9],
            slice[16]
        ),
        Lang::En => format!(
            "              └─ [0]ID=0x{:02X} [1]Cmd=0x{:02X} [2]St=0x{:02X} [5]Len={} | [6]FW%={}(0x{:02X}) [7]Chg={} [8..9]Volt={}mV(0x{:02X}{:02X}) | [10..15]={tail_hex} | [16]Sum=0x{:02X}",
            slice[0],
            slice[1],
            slice[2],
            slice[5],
            slice[6],
            slice[6],
            slice[7],
            mv,
            slice[8],
            slice[9],
            slice[16]
        ),
    }
}

/// Initial poll count summary for `--tray-diag`.
pub fn format_diag_poll_count(count: usize, lang: Lang) -> String {
    match lang {
        Lang::Zh => format!("  首次轻量电量扫描       : 发现 {count} 台白名单/自定义无线鼠标"),
        Lang::En => {
            format!("  Initial Battery Scan   : found {count} whitelisted/custom wireless mouse(s)")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toggles_and_detects_chinese_lang_ids() {
        assert_eq!(Lang::parse("zh"), Some(Lang::Zh));
        assert_eq!(Lang::parse("ZH-CN"), Some(Lang::Zh));
        assert_eq!(Lang::parse("zh_TW"), Some(Lang::Zh));
        assert_eq!(Lang::parse("en"), Some(Lang::En));
        assert_eq!(Lang::parse("en-US"), Some(Lang::En));
        assert_eq!(Lang::parse("English"), Some(Lang::En));
        assert_eq!(Lang::parse("fr"), None);
        assert_eq!(Lang::parse(""), None);

        assert_eq!(Lang::Zh.toggle(), Lang::En);
        assert_eq!(Lang::En.toggle(), Lang::Zh);
        assert_eq!(Lang::Zh.code(), "zh");
        assert_eq!(Lang::En.code(), "en");

        // Primary language ID 0x04 = LANG_CHINESE (zh-CN, zh-TW, zh-HK, zh-SG)
        assert!(Lang::is_chinese_lang_id(0x0804));
        assert!(Lang::is_chinese_lang_id(0x0404));
        assert!(Lang::is_chinese_lang_id(0x0C04));
        // Non-Chinese locales (en-US, en-GB, ja-JP, de-DE)
        assert!(!Lang::is_chinese_lang_id(0x0409));
        assert!(!Lang::is_chinese_lang_id(0x0809));
        assert!(!Lang::is_chinese_lang_id(0x0411));
        assert!(!Lang::is_chinese_lang_id(0x0407));
    }

    #[test]
    fn formats_interpolated_bilingual_strings() {
        assert_eq!(format_sleep_compact(300, Lang::Zh), "5 分钟");
        assert_eq!(format_sleep_compact(300, Lang::En), "5 min");
        assert_eq!(format_sleep_compact(45, Lang::Zh), "45 秒");
        assert_eq!(format_sleep_compact(45, Lang::En), "45 s");

        assert_eq!(
            format_dpi_compact(1600, Some(2), Some(4), Lang::Zh),
            "1600 (第 2/4 档)"
        );
        assert_eq!(
            format_dpi_compact(1600, Some(2), Some(4), Lang::En),
            "1600 (Stage 2/4)"
        );

        assert_eq!(format_last_updated("23:45", Lang::Zh), "上次刷新 23:45");
        assert_eq!(format_last_updated("23:45", Lang::En), "Updated 23:45");

        let zh = strings(Lang::Zh);
        let en = strings(Lang::En);
        assert_eq!(
            (zh.menu_display_mode, zh.menu_mode_widget, zh.menu_mode_tray),
            ("显示模式", "任务栏挂件", "仅托盘图标")
        );
        assert_eq!(
            (en.menu_display_mode, en.menu_mode_widget, en.menu_mode_tray),
            ("Display Mode", "Taskbar Widget", "Tray Icon Only")
        );
    }

    #[test]
    fn bilingual_perf_mode_and_lock_strings_are_complete() {
        use crate::protocol::{PerfLockReason, SensorMode};

        let all_modes = [
            SensorMode::LowPower,
            SensorMode::Standard,
            SensorMode::HighSpeed,
            SensorMode::Corded,
            SensorMode::Competitive,
            SensorMode::Extreme,
        ];
        let all_locks = [
            PerfLockReason::AutoCorded {
                wired: true,
                high_poll: false,
                turbo_20k: false,
            },
            PerfLockReason::AutoCorded {
                wired: false,
                high_poll: true,
                turbo_20k: false,
            },
            PerfLockReason::AutoCorded {
                wired: false,
                high_poll: false,
                turbo_20k: true,
            },
            PerfLockReason::AutoCorded {
                wired: false,
                high_poll: true,
                turbo_20k: true,
            },
            PerfLockReason::AutoCorded {
                wired: true,
                high_poll: true,
                turbo_20k: true,
            },
            PerfLockReason::UnverifiedModel,
            PerfLockReason::ReadOnlyProtocol,
            PerfLockReason::FirmwareUnsupported,
        ];

        for lang in [Lang::Zh, Lang::En] {
            let tr = strings(lang);
            for s in [
                tr.param_turbo_20k,
                tr.turbo_val_on,
                tr.turbo_val_off,
                tr.turbo_pill_on,
                tr.turbo_pill_off,
                tr.turbo_hint_20k,
                tr.turbo_hint_linked,
                tr.once_perf_label,
                tr.once_turbo_label,
                tr.once_raw_perf_label,
                tr.cli_writable_tag,
                tr.cli_readonly_tag,
            ] {
                assert!(!s.trim().is_empty());
            }
            for mode in all_modes {
                assert!(!sensor_mode_label(mode, lang).trim().is_empty());
                assert!(!mode.cli_name().is_empty());
            }
            for reason in all_locks {
                assert!(!perf_lock_hint(reason, lang).trim().is_empty());
            }
        }
    }
}
