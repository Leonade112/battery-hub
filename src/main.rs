//! Ultra-lightweight Windows wireless mouse battery monitor (Win32 Native HID & System Tray).
//!
//! Default (no arguments): runs the single-threaded Win32 tray icon & power-saving scheduler
//! (`windows_subsystem = "windows"` in Release so no console window flashes).
//! CLI modes (`--probe [--all]`, `--once [--raw]`, `--tray-diag`, `--help`): attaches to parent
//! console in Release and writes UTF-16 (`WriteConsoleW`) or CP-matched bytes (`WideCharToMultiByte`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod battery_state;
mod console;
mod flyout;
mod hid;
mod icon;
mod protocol;
mod registry;
mod settings;
mod tray;
mod widget;
mod widget_render;

use std::env;
use std::process::ExitCode;

use crate::battery_state::{
    BatteryCache, default_cache_path, make_device_key, now_unix_secs, resolve_target_percent,
    smooth_battery_level,
};
use crate::hid::{HidCollection, enumerate_hid};
use crate::protocol::{
    BatteryInfo, DriverInfo, collection_matches, read_battery, read_driver_info,
};
use crate::registry::{
    CustomDevice, DeviceSpec, ProtocolKind, is_known_mouse_vendor, load_custom_devices_next_to_exe,
    resolve_device,
};

macro_rules! outln {
    () => {
        crate::console::print_line("")
    };
    ($($arg:tt)*) => {
        crate::console::print_line(&format!($($arg)*))
    };
}

macro_rules! eoutln {
    ($($arg:tt)*) => {
        crate::console::eprint_line(&format!($($arg)*))
    };
}

fn print_usage() {
    outln!("battery_hub (Win32 Native HID & System Tray)");
    outln!();
    outln!("用法:");
    outln!("  battery_hub                   默认启动系统托盘常驻模式（无黑框，10 分钟防休眠轮询）");
    outln!(
        "  battery_hub --tray-diag       托盘诊断模式（打印 HICON、NIM_ADD、GetLastError 及 GUID/uID 模式）"
    );
    outln!(
        "  battery_hub --probe [--all]   扫描本机自定义 UsagePage (0xFF00~0xFFFF) 及目标鼠标 Vendor HID 通道"
    );
    outln!(
        "  battery_hub --once [--raw]    单次采集白名单与 custom_devices.txt 鼠标（--raw 打印逐字节解析）"
    );
    outln!("  battery_hub --help            显示此帮助信息");
}

fn is_probe_candidate(c: &HidCollection, custom: &[CustomDevice], show_all: bool) -> bool {
    if show_all {
        return true;
    }
    let vendor_page = c.usage_page >= 0xFF00;
    let known_vendor_channel = (is_known_mouse_vendor(c.vid)
        || custom.iter().any(|d| d.vid == c.vid))
        && (c.usage_page != 0x0001
            || c.usage == 0x0000
            || c.input_len >= 16
            || c.output_len >= 16
            || c.feature_len >= 16);
    vendor_page || known_vendor_channel
}

fn run_probe(show_all: bool) {
    let custom = load_custom_devices_next_to_exe();
    let mut colls = enumerate_hid();
    colls.sort_by(|a, b| {
        (a.vid, a.pid, a.interface, a.usage_page, a.usage, &a.path).cmp(&(
            b.vid,
            b.pid,
            b.interface,
            b.usage_page,
            b.usage,
            &b.path,
        ))
    });

    let matched: Vec<&HidCollection> = colls
        .iter()
        .filter(|c| is_probe_candidate(c, &custom, show_all))
        .collect();

    outln!(
        "=== HID 通道探测 (--probe{})：共扫描 {} 个集合，匹配 {} 个（外置自定义设备 {} 条）===",
        if show_all { " --all" } else { "" },
        colls.len(),
        matched.len(),
        custom.len()
    );
    if matched.is_empty() {
        outln!("未发现符合条件的 Vendor / 目标鼠标 HID 通道。");
        return;
    }

    for (idx, c) in matched.iter().enumerate() {
        let iface_str = match c.interface {
            Some(mi) => format!("MI_{mi:02X}"),
            None => "N/A  ".to_string(),
        };
        let whitelist_tag = match resolve_device(c.vid, c.pid, &custom) {
            Some(resolved) => {
                let channel_ok = if collection_matches(c, &resolved.spec) {
                    "匹配控制通道"
                } else {
                    "同设备其他集合"
                };
                let src = if resolved.is_custom {
                    "自定义"
                } else {
                    "白名单"
                };
                format!(
                    " [{src}: {} | {:?} | {}]",
                    resolved.display_name, resolved.spec.protocol, channel_ok
                )
            }
            None if is_known_mouse_vendor(c.vid) => " [已知鼠标厂商·未入表PID]".to_string(),
            None => String::new(),
        };

        outln!();
        outln!(
            "[{:02}] VID:{:04X} PID:{:04X}  {}  UP:0x{:04X} Usage:0x{:04X}  In:{:<3} Out:{:<3} Feat:{:<3}{}",
            idx + 1,
            c.vid,
            c.pid,
            iface_str,
            c.usage_page,
            c.usage,
            c.input_len,
            c.output_len,
            c.feature_len,
            whitelist_tag
        );
        if !c.product.is_empty() || !c.manufacturer.is_empty() {
            outln!(
                "     Product: \"{}\"  Manufacturer: \"{}\"  Rev: 0x{:04X}",
                c.product,
                c.manufacturer,
                c.version_number
            );
        }
        outln!("     Path: {}", c.path);
    }
}

fn format_sleep(secs: u16) -> String {
    if secs >= 60 && secs.is_multiple_of(60) {
        format!("{} 分钟 ({}s)", secs / 60, secs)
    } else {
        format!("{secs} 秒")
    }
}

fn format_bool(v: Option<bool>) -> &'static str {
    match v {
        Some(true) => "开启",
        Some(false) => "关闭",
        None => "N/A",
    }
}

fn format_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn print_raw_battery_details(spec: &DeviceSpec, bat: &BatteryInfo, verbose_raw: bool) {
    if let Some(raw) = &bat.raw_battery {
        let slice = raw.as_slice();
        outln!("    原始电量包: [{}B] {}", slice.len(), format_hex(slice));
        if verbose_raw && spec.protocol == ProtocolKind::Compx17 && slice.len() >= 17 {
            let mv = u16::from_be_bytes([slice[8], slice[9]]);
            outln!(
                "              └─ [0]ID=0x{:02X} [1]Cmd=0x{:02X} [2]St=0x{:02X} [5]Len={} | [6]固件%={}(0x{:02X}) [7]充电={} [8..9]电压={}mV(0x{:02X}{:02X}) | [10..15]={} | [16]Sum=0x{:02X}",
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
                format_hex(&slice[10..16]),
                slice[16]
            );
        }
    }
    if verbose_raw {
        if let Some(raw_on) = &bat.raw_online {
            let slice = raw_on.as_slice();
            outln!("    原始在线包: [{}B] {}", slice.len(), format_hex(slice));
        }
        if let Some(addr) = bat.device_addr {
            outln!(
                "    设备地址  : {:02X}:{:02X}:{:02X}  (Bibimbap localStorage 键名: bat_{:02x}{:02x}{:02x})",
                addr[0],
                addr[1],
                addr[2],
                addr[0],
                addr[1],
                addr[2]
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn print_mouse_report(
    idx: usize,
    coll: &HidCollection,
    spec: &DeviceSpec,
    base_name: &str,
    smoothed_percent: Option<u8>,
    battery: Result<BatteryInfo, protocol::ProtocolError>,
    driver: Result<DriverInfo, protocol::ProtocolError>,
    verbose_raw: bool,
) {
    let driver_ref = driver.as_ref().ok();
    let display_name = driver_ref
        .and_then(|d| d.detected_model)
        .or_else(|| battery.as_ref().ok().and_then(|b| b.detected_model))
        .unwrap_or(base_name);

    outln!();
    outln!(
        "[{idx}] {display_name}  (VID:{:04X} PID:{:04X} | {:?})",
        coll.vid,
        coll.pid,
        spec.protocol
    );
    outln!(
        "    连接方式 : {}  (通道 UP=0x{:04X}:0x{:04X}, {})",
        spec.connection.label(),
        coll.usage_page,
        coll.usage,
        coll.interface
            .map(|i| format!("MI_{i:02X}"))
            .unwrap_or_else(|| "单接口".to_string())
    );

    match &battery {
        Ok(bat) if bat.online => {
            let shown = smoothed_percent
                .or(bat.voltage_percent)
                .or(bat.percent)
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| "N/A".to_string());
            let raw_pct = bat
                .percent
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| "N/A".to_string());
            let curve_pct = bat
                .voltage_percent
                .map(|vp| format!(", 电压曲线={vp}%"))
                .unwrap_or_default();
            let chg = match bat.charging {
                Some(true) => "充电中",
                Some(false) => "未充电（电池供电）",
                None => "未知",
            };
            let mv = bat
                .voltage_mv
                .map(|v| format!(" | 电压: {v} mV"))
                .unwrap_or_default();
            outln!("    在线状态 : 在线");
            outln!("    电量状态 : {shown}（平滑显示；固件Byte6={raw_pct}{curve_pct}）| {chg}{mv}");
            print_raw_battery_details(spec, bat, verbose_raw);
        }
        Ok(bat) => {
            let cached_str = smoothed_percent
                .map(|p| format!("上次缓存 {p}%"))
                .unwrap_or_else(|| "N/A".to_string());
            outln!("    在线状态 : 休眠 / 未连接（接收器在线，未主动唤醒鼠标）");
            outln!("    电量状态 : {cached_str}");
            print_raw_battery_details(spec, bat, verbose_raw);
        }
        Err(err) => {
            outln!("    在线状态 : 读取失败 ({err})");
        }
    }

    match driver {
        Ok(info) => {
            let dpi_line = match (info.active_dpi, info.active_dpi_stage, &info.dpi_stages) {
                (Some(dpi), Some(stage), Some(all)) => {
                    let list = all
                        .iter()
                        .map(|v| v.to_string())
                        .collect::<Vec<_>>()
                        .join(" / ");
                    format!("{dpi} DPI（第 {stage}/{} 档：[{}]）", all.len(), list)
                }
                (Some(dpi), _, _) => format!("{dpi} DPI"),
                _ => "N/A".to_string(),
            };
            let polling = info
                .polling_rate_hz
                .map(|hz| format!("{hz} Hz"))
                .unwrap_or_else(|| "N/A".to_string());
            let lod = info
                .lod_mm
                .map(|mm| format!("{mm:.1} mm"))
                .unwrap_or_else(|| "N/A".to_string());
            let sleep = info
                .sleep_secs
                .map(format_sleep)
                .unwrap_or_else(|| "N/A".to_string());
            let debounce = info
                .debounce_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "N/A".to_string());
            let profile = info
                .active_profile
                .map(|p| format!("Profile {p}"))
                .unwrap_or_else(|| "N/A".to_string());
            let fw = match (
                info.mouse_firmware.as_deref(),
                info.dongle_firmware.as_deref(),
            ) {
                (Some(m), Some(d)) => format!("鼠标 {m} / 接收器 {d}"),
                (Some(m), None) => format!("鼠标 {m}"),
                (None, Some(d)) => format!("接收器 {d}"),
                (None, None) => "N/A".to_string(),
            };

            outln!("    当前 DPI : {dpi_line}");
            outln!("    回报率   : {polling}");
            outln!("    LOD 高度 : {lod}");
            outln!("    休眠时间 : {sleep}");
            outln!("    按键去抖 : {debounce}");
            outln!(
                "    传感器项 : MotionSync={} | 直线修正={} | 波纹控制={}",
                format_bool(info.motion_sync),
                format_bool(info.angle_snapping),
                format_bool(info.ripple_control)
            );
            outln!("    配置/固件: {profile} | {fw}");
        }
        Err(err) => {
            outln!("    驱动参数 : 读取失败 ({err})");
        }
    }
}

fn run_once(verbose_raw: bool) {
    let custom = load_custom_devices_next_to_exe();
    let cache_path = default_cache_path();
    let mut cache = BatteryCache::load_file(&cache_path);
    let now = now_unix_secs();
    let colls = enumerate_hid();

    let mut targets: Vec<(&HidCollection, DeviceSpec, String, bool)> = Vec::new();
    let mut seen_instances: Vec<String> = Vec::new();

    for c in &colls {
        let Some(resolved) = resolve_device(c.vid, c.pid, &custom) else {
            continue;
        };
        if !collection_matches(c, &resolved.spec) {
            continue;
        }
        let instance_key = format!(
            "{:04x}:{:04x}:{}",
            c.vid,
            c.pid,
            c.instance_prefix().to_ascii_lowercase()
        );
        if seen_instances.iter().any(|k| k == &instance_key) {
            continue;
        }
        seen_instances.push(instance_key);
        targets.push((
            c,
            resolved.spec,
            resolved.display_name.to_string(),
            resolved.is_custom,
        ));
    }

    outln!(
        "=== 白名单无线鼠标单次采集 (--once{})：发现 {} 台设备 ===",
        if verbose_raw { " --raw" } else { "" },
        targets.len()
    );
    if targets.is_empty() {
        outln!("未检测到已连接的白名单鼠标或接收器。");
        outln!(
            "提示：如已插上新设备，请先运行 `battery_hub --probe` 查看 VID/PID，或写入同目录 `custom_devices.txt`。"
        );
        return;
    }

    let mut cache_dirty = false;
    for (idx, (coll, spec, base_name, is_custom)) in targets.iter().enumerate() {
        // Strictly separated calls: each opens and immediately closes its own Win32 HID handle.
        let battery = read_battery(coll, spec);
        let is_online = matches!(&battery, Ok(b) if b.online);
        let driver = if is_online {
            read_driver_info(coll, spec)
        } else {
            Ok(DriverInfo::default())
        };

        let smoothed = match &battery {
            Ok(bat) if bat.online => {
                let key = make_device_key(bat.device_addr, coll.vid, coll.pid);
                let charging = bat.charging.unwrap_or(false);
                let target = resolve_target_percent(
                    spec.protocol,
                    bat.percent,
                    bat.voltage_percent,
                    charging,
                );
                target.map(|t| {
                    let prev = cache.get(&key).cloned();
                    let (lvl, lvl_ts) =
                        smooth_battery_level(prev.as_ref(), t, bat.percent, charging, now);
                    let persist_name = if *is_custom {
                        Some(base_name.as_str())
                    } else {
                        driver
                            .as_ref()
                            .ok()
                            .and_then(|d| d.detected_model)
                            .or(bat.detected_model)
                    };
                    cache.upsert(&key, lvl, lvl_ts, now, persist_name);
                    cache_dirty = true;
                    lvl
                })
            }
            Ok(bat) => {
                let key = make_device_key(bat.device_addr, coll.vid, coll.pid);
                cache.get(&key).map(|c| c.level)
            }
            Err(_) => None,
        };

        print_mouse_report(
            idx + 1,
            coll,
            spec,
            base_name,
            smoothed,
            battery,
            driver,
            verbose_raw,
        );
    }

    if cache_dirty {
        let _ = cache.save_file(&cache_path);
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        let code = tray::run_tray();
        return if code == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    console::attach_parent_console_if_needed();

    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|a| a == "--tray-diag") {
        let code = tray::run_tray_diag();
        return if code == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    if args.iter().any(|a| a == "--probe") {
        let show_all = args.iter().any(|a| a == "--all");
        run_probe(show_all);
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|a| a == "--once") {
        let verbose_raw = args.iter().any(|a| a == "--raw");
        run_once(verbose_raw);
        return ExitCode::SUCCESS;
    }

    eoutln!("未知参数: {}", args.join(" "));
    outln!();
    print_usage();
    ExitCode::FAILURE
}
