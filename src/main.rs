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
mod i18n;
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
    BatteryCache, SiblingEndpoint, default_cache_path, make_device_key, now_unix_secs,
    resolve_canonical_key, resolve_target_percent, smooth_battery_level,
};
use crate::hid::{HidCollection, enumerate_hid};
use crate::i18n::Lang;
use crate::protocol::{
    BatteryInfo, DriverInfo, SensorMode, WriteParam, collection_dedup_key, collection_matches,
    collection_priority, plan_write, poll_endpoint_devices, write_capabilities,
    write_param_with_trace_slot,
};
use crate::registry::{
    Brand, ConnectionMode, CustomDevice, DeviceSpec, ProtocolKind, SensorKind,
    is_known_mouse_vendor, load_custom_devices_next_to_exe, resolve_device,
};
use crate::settings::{AppSettings, default_settings_path};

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

fn print_usage(lang: Lang) {
    let tr = i18n::strings(lang);
    outln!("battery_hub (Win32 Native HID & System Tray)");
    outln!();
    outln!("{}", tr.cli_usage_heading);
    outln!("{}", tr.cli_usage_default);
    outln!("{}", tr.cli_usage_tray_diag);
    outln!("{}", tr.cli_usage_probe);
    outln!("{}", tr.cli_usage_once);
    outln!("{}", tr.cli_usage_set_dry_run);
    outln!("{}", tr.cli_usage_verify_write);
    outln!("{}", tr.cli_usage_help);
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

fn run_probe(show_all: bool, lang: Lang) {
    let tr = i18n::strings(lang);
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
        "{}",
        i18n::format_probe_banner(show_all, colls.len(), matched.len(), custom.len(), lang)
    );
    if matched.is_empty() {
        outln!("{}", tr.probe_none);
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
                    tr.probe_match_ctrl
                } else {
                    tr.probe_other_coll
                };
                let src = if resolved.is_custom {
                    tr.probe_src_custom
                } else {
                    tr.probe_src_builtin
                };
                format!(
                    " [{src}: {} | {:?} | {}]",
                    resolved.display_name, resolved.spec.protocol, channel_ok
                )
            }
            None if is_known_mouse_vendor(c.vid) => tr.probe_known_vendor_unlisted.to_string(),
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

fn format_bool(v: Option<bool>, lang: Lang) -> &'static str {
    let tr = i18n::strings(lang);
    match v {
        Some(true) => tr.cli_bool_on,
        Some(false) => tr.cli_bool_off,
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

fn print_raw_battery_details(spec: &DeviceSpec, bat: &BatteryInfo, verbose_raw: bool, lang: Lang) {
    let tr = i18n::strings(lang);
    if let Some(raw) = &bat.raw_battery {
        let slice = raw.as_slice();
        outln!(
            "{} [{}B] {}",
            tr.once_raw_battery_label,
            slice.len(),
            format_hex(slice)
        );
        if verbose_raw && spec.protocol == ProtocolKind::Compx17 && slice.len() >= 17 {
            let tail_hex = format_hex(&slice[10..16]);
            outln!(
                "{}",
                i18n::format_compx_raw_breakdown(slice, &tail_hex, lang)
            );
        }
    }
    if verbose_raw {
        if let Some(raw_on) = &bat.raw_online {
            let slice = raw_on.as_slice();
            outln!(
                "{} [{}B] {}",
                tr.once_raw_online_label,
                slice.len(),
                format_hex(slice)
            );
        }
        if let Some(addr) = bat.device_addr {
            outln!(
                "{} {:02X}:{:02X}:{:02X}  ({}: bat_{:02x}{:02x}{:02x})",
                tr.once_device_addr_label,
                addr[0],
                addr[1],
                addr[2],
                tr.once_bibimbap_key_label,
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
    lang: Lang,
) {
    let tr = i18n::strings(lang);
    let driver_ref = driver.as_ref().ok();
    let display_name = driver_ref
        .and_then(|d| d.dynamic_model_name.as_deref())
        .or_else(|| driver_ref.and_then(|d| d.detected_model))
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
        "{} {}  ({} UP=0x{:04X}:0x{:04X}, {})",
        tr.once_conn_label,
        spec.connection.label(lang),
        tr.once_channel_word,
        coll.usage_page,
        coll.usage,
        coll.interface
            .map(|i| format!("MI_{i:02X}"))
            .unwrap_or_else(|| tr.once_single_iface.to_string())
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
            outln!("{} {}", tr.once_status_label, tr.once_status_online);
            outln!(
                "{} {}",
                tr.once_battery_label,
                i18n::format_once_battery_detail(
                    &shown,
                    &raw_pct,
                    bat.voltage_percent,
                    bat.charging,
                    bat.voltage_mv,
                    lang
                )
            );
            print_raw_battery_details(spec, bat, verbose_raw, lang);
        }
        Ok(bat) => {
            let cached_str = i18n::format_cached_percent_cli(smoothed_percent, lang);
            outln!("{} {}", tr.once_status_label, tr.once_status_sleeping);
            outln!("{} {cached_str}", tr.once_battery_label);
            print_raw_battery_details(spec, bat, verbose_raw, lang);
        }
        Err(err) => {
            outln!("{} {} ({err})", tr.once_status_label, tr.once_read_failed);
        }
    }

    match driver {
        Ok(info) => {
            let dpi_line = match info.active_dpi {
                Some(dpi) => i18n::format_dpi_cli(
                    dpi,
                    info.active_dpi_stage,
                    info.dpi_stages.as_deref(),
                    lang,
                ),
                None => "N/A".to_string(),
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
                .map(|s| i18n::format_sleep_cli(s, lang))
                .unwrap_or_else(|| "N/A".to_string());
            let debounce = info
                .debounce_ms
                .map(|ms| format!("{ms} ms"))
                .unwrap_or_else(|| "N/A".to_string());
            let profile = info
                .active_profile
                .map(|p| format!("Profile {p}"))
                .unwrap_or_else(|| "N/A".to_string());
            let fw = i18n::format_firmware_cli(
                info.mouse_firmware.as_deref(),
                info.dongle_firmware.as_deref(),
                lang,
            );

            outln!("{} {dpi_line}", tr.once_dpi_label);
            outln!("{} {polling}", tr.once_polling_label);
            outln!("{} {lod}", tr.once_lod_label);
            outln!("{} {sleep}", tr.once_sleep_label);
            outln!("{} {debounce}", tr.once_debounce_label);
            outln!(
                "{} MotionSync={} | {}={} | {}={}",
                tr.once_sensor_label,
                format_bool(info.motion_sync, lang),
                tr.once_angle_label,
                format_bool(info.angle_snapping, lang),
                tr.once_ripple_label,
                format_bool(info.ripple_control, lang)
            );
            let caps = write_capabilities(spec, &info);
            if let Some(mode) = info.sensor_mode {
                let access = if caps.writable && !caps.sensor_modes.is_empty() {
                    let opts: Vec<&str> = caps
                        .sensor_modes
                        .iter()
                        .map(|m| i18n::sensor_mode_label(*m, lang))
                        .collect();
                    format!("{} [{}]", tr.cli_writable_tag, opts.join(" / "))
                } else if let Some(lock) = caps.sensor_mode_lock {
                    format!(
                        "{}: {}",
                        tr.cli_readonly_tag,
                        i18n::perf_lock_hint(lock, lang)
                    )
                } else {
                    tr.cli_readonly_tag.to_string()
                };
                outln!(
                    "{} {} ({access})",
                    tr.once_perf_label,
                    i18n::sensor_mode_label(mode, lang)
                );
            }
            if let Some(turbo) = info.turbo_20k {
                let access = if caps.writable && caps.can_turbo_20k {
                    tr.cli_writable_tag.to_string()
                } else if let Some(lock) = caps.turbo_20k_lock {
                    format!(
                        "{}: {}",
                        tr.cli_readonly_tag,
                        i18n::perf_lock_hint(lock, lang)
                    )
                } else {
                    tr.cli_readonly_tag.to_string()
                };
                outln!(
                    "{} {} ({access})",
                    tr.once_turbo_label,
                    format_bool(Some(turbo), lang)
                );
            }
            if verbose_raw && let Some(raw) = info.perf_raw {
                let mut parts: Vec<String> = Vec::new();
                if !raw.mode_slice().is_empty() {
                    parts.push(format!(
                        "{}=[{}]",
                        raw.mode_tag,
                        format_hex(raw.mode_slice())
                    ));
                }
                if !raw.turbo_slice().is_empty() {
                    parts.push(format!(
                        "{}=[{}]",
                        raw.turbo_tag,
                        format_hex(raw.turbo_slice())
                    ));
                }
                if !parts.is_empty() {
                    outln!(
                        "{} {} | writable_modes={:?} lock={:?} can_turbo={} linked={}",
                        tr.once_raw_perf_label,
                        parts.join(" | "),
                        caps.sensor_modes,
                        caps.sensor_mode_lock,
                        caps.can_turbo_20k,
                        caps.turbo_links_perf_mode
                    );
                }
            }
            outln!("{} {profile} | {fw}", tr.once_profile_fw_label);
        }
        Err(err) => {
            outln!("{} {} ({err})", tr.once_driver_label, tr.once_read_failed);
        }
    }
}

fn run_once(verbose_raw: bool, lang: Lang) {
    let tr = i18n::strings(lang);
    let custom = load_custom_devices_next_to_exe();
    let cache_path = default_cache_path();
    let mut cache = BatteryCache::load_file(&cache_path);
    let now = now_unix_secs();
    let mut colls = enumerate_hid();
    colls.sort_by_key(|c| {
        resolve_device(c.vid, c.pid, &custom)
            .map(|r| collection_priority(c, &r.spec))
            .unwrap_or(1)
    });

    let mut targets: Vec<(&HidCollection, DeviceSpec, String, bool)> = Vec::new();
    let mut seen_instances: Vec<String> = Vec::new();

    for c in &colls {
        let Some(resolved) = resolve_device(c.vid, c.pid, &custom) else {
            continue;
        };
        if !collection_matches(c, &resolved.spec) {
            continue;
        }
        let instance_key = collection_dedup_key(c, &resolved.spec);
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

    if targets.is_empty() {
        outln!("{}", i18n::format_once_banner(verbose_raw, 0, lang));
        outln!("{}", tr.once_none);
        outln!("{}", tr.once_hint);
        return;
    }

    let mut raw_polls = Vec::with_capacity(targets.len());
    for (coll, spec, base_name, is_custom) in &targets {
        // Strictly separated calls: each opens and immediately closes its own Win32 HID handle.
        let slots = poll_endpoint_devices(coll, &colls, spec, true);
        for slot in slots {
            let driver = match slot.driver {
                Some((d, _)) => Ok(d),
                None => Ok(DriverInfo::default()),
            };
            raw_polls.push((
                *coll,
                *spec,
                base_name.as_str(),
                *is_custom,
                slot.canonical_key,
                slot.dynamic_name,
                slot.battery,
                driver,
            ));
        }
    }

    outln!(
        "{}",
        i18n::format_once_banner(verbose_raw, raw_polls.len(), lang)
    );
    if raw_polls.is_empty() {
        outln!("{}", tr.once_none);
        outln!("{}", tr.once_hint);
        return;
    }

    let sibling_keys: Vec<_> = raw_polls
        .iter()
        .filter(|(_, spec, ..)| spec.connection == ConnectionMode::Wireless)
        .map(|(coll, spec, _, _, key_ov, _, battery, _)| {
            let (addr, online) = match battery {
                Ok(b) => (b.device_addr, b.online),
                Err(_) => (None, false),
            };
            (
                key_ov
                    .clone()
                    .unwrap_or_else(|| make_device_key(addr, coll.vid, coll.pid)),
                spec.brand,
                spec.protocol,
                spec.connection,
                online,
            )
        })
        .collect();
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

    raw_polls.sort_by_key(|r| matches!(r.6, Ok(ref b) if b.charging == Some(true)));

    let mut cache_dirty = false;
    for (idx, (coll, spec, base_name, is_custom, key_ov, dyn_name, battery, driver)) in
        raw_polls.into_iter().enumerate()
    {
        let smoothed = match &battery {
            Ok(bat) if bat.online => {
                let key = key_ov.unwrap_or_else(|| {
                    resolve_canonical_key(
                        bat.device_addr,
                        coll.vid,
                        coll.pid,
                        spec.brand,
                        spec.protocol,
                        spec.connection,
                        None,
                        &sibling_refs,
                        &cache,
                    )
                });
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
                    let persist_name = if is_custom {
                        Some(base_name)
                    } else if let Some(ref dn) = dyn_name {
                        Some(dn.as_str())
                    } else {
                        driver
                            .as_ref()
                            .ok()
                            .and_then(|d| d.detected_model)
                            .or(bat.detected_model)
                    };
                    cache.upsert(&key, lvl, lvl_ts, now, persist_name, charging);
                    cache_dirty = true;
                    lvl
                })
            }
            Ok(bat) => {
                let key = key_ov.unwrap_or_else(|| {
                    resolve_canonical_key(
                        bat.device_addr,
                        coll.vid,
                        coll.pid,
                        spec.brand,
                        spec.protocol,
                        spec.connection,
                        None,
                        &sibling_refs,
                        &cache,
                    )
                });
                cache.get(&key).map(|c| c.level)
            }
            Err(_) => None,
        };

        let effective_base = dyn_name.as_deref().unwrap_or(base_name);
        print_mouse_report(
            idx + 1,
            coll,
            &spec,
            effective_base,
            smoothed,
            battery,
            driver,
            verbose_raw,
            lang,
        );
    }

    if cache_dirty {
        let _ = cache.save_file(&cache_path);
    }
}

fn parse_bool_arg(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn parse_sensor_mode_arg(raw: &str) -> Option<SensorMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "lp" | "eco" | "low" | "lowpower" | "low_power" => Some(SensorMode::LowPower),
        "std" | "standard" | "base" | "basic" | "normal" | "off" => Some(SensorMode::Standard),
        "hp" | "high" | "highspeed" | "high_speed" | "hyper" => Some(SensorMode::HighSpeed),
        "corded" => Some(SensorMode::Corded),
        "comp" | "competitive" | "shard" | "athletics" => Some(SensorMode::Competitive),
        "extreme" | "max" | "ultra" | "shardmax" | "20k" => Some(SensorMode::Extreme),
        _ => None,
    }
}

fn parse_dry_run_param(token: &str, default_stage: u8) -> Result<WriteParam, String> {
    let Some((k, v)) = token.split_once('=') else {
        return Err(format!("expected key=value, got `{token}`"));
    };
    let key = k.trim().to_ascii_lowercase();
    let val = v.trim();
    match key.as_str() {
        "stage" | "dpi_stage" => val
            .parse::<u8>()
            .map(WriteParam::ActiveDpiStage)
            .map_err(|_| format!("invalid stage `{val}`")),
        "dpi" => val
            .parse::<u32>()
            .map(|dpi| WriteParam::DpiStageValue {
                stage: default_stage,
                dpi,
            })
            .map_err(|_| format!("invalid dpi `{val}`")),
        "polling" | "rate" => val
            .parse::<u16>()
            .map(WriteParam::PollingRateHz)
            .map_err(|_| format!("invalid polling rate `{val}`")),
        "lod" => {
            let mm: f32 = val.parse().map_err(|_| format!("invalid lod `{val}`"))?;
            let tenths = (mm * 10.0).round();
            if !(1.0..=50.0).contains(&tenths) {
                return Err(format!("lod out of range `{val}`"));
            }
            Ok(WriteParam::LodTenthsMm(tenths as u8))
        }
        "sleep" => {
            let secs = if let Some(mins) = val.strip_suffix('m') {
                mins.parse::<u16>()
                    .map(|m| m.saturating_mul(60))
                    .map_err(|_| format!("invalid sleep `{val}`"))?
            } else {
                val.strip_suffix('s')
                    .unwrap_or(val)
                    .parse::<u16>()
                    .map_err(|_| format!("invalid sleep `{val}`"))?
            };
            Ok(WriteParam::SleepSecs(secs))
        }
        "debounce" => val
            .strip_suffix("ms")
            .unwrap_or(val)
            .parse::<u8>()
            .map(WriteParam::DebounceMs)
            .map_err(|_| format!("invalid debounce `{val}`")),
        "ms" | "motionsync" | "motion_sync" => parse_bool_arg(val)
            .map(WriteParam::MotionSync)
            .ok_or_else(|| format!("invalid bool `{val}`")),
        "angle" | "angle_snapping" => parse_bool_arg(val)
            .map(WriteParam::AngleSnapping)
            .ok_or_else(|| format!("invalid bool `{val}`")),
        "ripple" | "ripple_control" => parse_bool_arg(val)
            .map(WriteParam::RippleControl)
            .ok_or_else(|| format!("invalid bool `{val}`")),
        "perf" | "mode" | "sensor_mode" | "performance" => parse_sensor_mode_arg(val)
            .map(WriteParam::SensorMode)
            .ok_or_else(|| {
                format!(
                    "invalid sensor mode `{val}` (use lp, standard, high, competitive, extreme)"
                )
            }),
        "turbo" | "turbo20k" | "20k" => parse_bool_arg(val)
            .map(WriteParam::Turbo20k)
            .ok_or_else(|| format!("invalid bool `{val}` (use on|off)")),
        _ => Err(format!(
            "unknown key `{key}` (supported: stage, dpi, polling, lod, sleep, debounce, ms, angle, ripple, perf, turbo)"
        )),
    }
}

fn synthetic_dry_run_profile(sensor_arg: Option<&str>, wired: bool) -> (DeviceSpec, DriverInfo) {
    let (brand, protocol, pid, sensor, name, cid_mid, stages) =
        match sensor_arg.unwrap_or("3955").to_ascii_lowercase().as_str() {
            "x1" | "xs1" | "x2h" => (
                Brand::Pulsar,
                ProtocolKind::Compx17,
                if wired { 0x3509 } else { 0x5406 },
                SensorKind::PulsarX1,
                "Pulsar X2H CrazyLight Mini (simulated)",
                Some((87, 23)),
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
            "3950" => (
                Brand::Pulsar,
                ProtocolKind::Compx17,
                if wired { 0x7506 } else { 0x5501 },
                SensorKind::Pulsar3950,
                "Pulsar ZywOo Gen.2 (simulated)",
                Some((87, 68)),
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
            "atk" | "atk_ultra" | "f1v2" => (
                Brand::Atk,
                ProtocolKind::Compx17,
                if wired { 0x11E4 } else { 0x11D9 },
                SensorKind::AtkUltra,
                "ATK F1 Ultimate 2.0 (simulated)",
                Some((1, 8)),
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
            "atk3955" | "f1v2+" => (
                Brand::Atk,
                ProtocolKind::Compx17,
                if wired { 0x129C } else { 0x11D9 },
                SensorKind::AtkPaw3955Master,
                "ATK F1 Ultimate 2.0+ (simulated)",
                Some((1, 59)),
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
            "scyrox3955" => (
                Brand::Scyrox,
                ProtocolKind::Compx17,
                if wired { 0xF515 } else { 0xF517 },
                SensorKind::Scyrox3955,
                "Scyrox V8s CompX (simulated)",
                Some((0x3E, 5)),
                vec![400, 800, 1600, 3200, 6400],
            ),
            "scyrox64" | "v8s" | "v6s" => (
                Brand::Scyrox,
                ProtocolKind::Scyrox64,
                if wired { 0x000D } else { 0x000E },
                SensorKind::Native,
                "Scyrox V8s S-Center 2.0 (simulated)",
                None,
                vec![400, 800, 1600, 3200, 6400],
            ),
            "nordic54" | "bitmouse" | "zero" => (
                Brand::Atk,
                ProtocolKind::Nordic54,
                if wired { 0x1154 } else { 0x1155 },
                SensorKind::Native,
                "ATK Zero BITMOUSE (simulated)",
                Some((1, 1)),
                vec![400, 800, 1600, 3200],
            ),
            "wlmouse" | "wl" | "beast" | "beastx" => (
                Brand::Wlmouse,
                ProtocolKind::Wlmouse,
                if wired { 0xA871 } else { 0xA870 },
                SensorKind::Wlmouse30k,
                "WLmouse Beast X Pro (simulated)",
                None,
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
            "wlmouse_v2" | "wlv2" | "beastxv2" | "huanm" => (
                Brand::Wlmouse,
                ProtocolKind::Wlmouse,
                if wired { 0xA857 } else { 0xA856 },
                SensorKind::Wlmouse50k,
                "WLmouse Beast X V2 (simulated)",
                None,
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
            "wlmouse_26k" | "beast8k" => (
                Brand::Wlmouse,
                ProtocolKind::Wlmouse,
                if wired { 0xA884 } else { 0xA883 },
                SensorKind::Wlmouse26k,
                "WLmouse Beast X 8K (simulated)",
                None,
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
            "wlmouse_1k" => (
                Brand::Wlmouse,
                ProtocolKind::Wlmouse,
                0xA882,
                SensorKind::Wlmouse30k,
                "WLmouse 1K Receiver (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "wlmouse4k" | "wl4k" | "beast4k" => (
                Brand::Wlmouse,
                ProtocolKind::Wlmouse4k,
                if wired { 0xA888 } else { 0xA887 },
                SensorKind::Wlmouse26k,
                "WLmouse Beast X 4K (simulated read-only)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "lamzu" | "aurora" | "inca" => (
                Brand::Lamzu,
                ProtocolKind::Lamzu,
                if wired { 0x0009 } else { 0x0010 },
                SensorKind::Native,
                "LAMZU Inca 8K (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "lamzu3554" | "atlantis" => (
                Brand::Lamzu,
                ProtocolKind::Compx17,
                if wired { 0xF50F } else { 0xF50D },
                SensorKind::Lamzu3395,
                "LAMZU Atlantis 1K (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "zowie" | "dw" => (
                Brand::Zowie,
                ProtocolKind::Zowie,
                if wired { 0x8005 } else { 0x800A },
                SensorKind::Native,
                "ZOWIE DW 4K Receiver (simulated driverless)",
                None,
                vec![],
            ),
            "mchose" | "l7" => (
                Brand::Mchose,
                ProtocolKind::Mchose,
                if wired { 0x4015 } else { 0x1020 },
                SensorKind::Native,
                "MCHOSE L7 Ultra (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "mchose_g3" | "g3v2" => (
                Brand::Mchose,
                ProtocolKind::Mchose,
                if wired { 0x418C } else { 0x4245 },
                SensorKind::Native,
                "MCHOSE G3 V2 (simulated read-only)",
                None,
                vec![],
            ),
            "razer" | "dav3" => (
                Brand::Razer,
                ProtocolKind::Razer,
                if wired { 0x00B6 } else { 0x00B7 },
                SensorKind::Native,
                "Razer DeathAdder V3 Pro (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "logitech" | "logi" | "gpx2" => (
                Brand::Logitech,
                ProtocolKind::Logitech,
                if wired { 0xC09B } else { 0xC547 },
                SensorKind::Native,
                "Logitech PRO X SUPERLIGHT 2 (simulated host)",
                None,
                vec![800],
            ),
            "logitech_onboard" | "logi_onboard" => (
                Brand::Logitech,
                ProtocolKind::Logitech,
                if wired { 0xC09B } else { 0xC547 },
                SensorKind::Native,
                "Logitech PRO X SUPERLIGHT 2 (simulated onboard)",
                None,
                vec![800],
            ),
            "vgn" | "vxe" | "vgn_f2" => (
                Brand::Vgn,
                ProtocolKind::Compx17,
                if wired { 0xFB57 } else { 0xFB56 },
                SensorKind::Vgn3395,
                "VGN Dragonfly F2 Master+ (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "finalmouse" | "ulx" => (
                Brand::Finalmouse,
                ProtocolKind::Finalmouse,
                if wired { 0x0102 } else { 0x0100 },
                SensorKind::Native,
                "Finalmouse UltralightX (simulated)",
                None,
                vec![800],
            ),
            "rapoo" | "vt9" => (
                Brand::Rapoo,
                ProtocolKind::Rapoo,
                if wired { 0x4405 } else { 0x1205 },
                SensorKind::Native,
                "Rapoo VT9 Pro (simulated read-only)",
                None,
                vec![800, 1600],
            ),
            "asus" | "rog" | "harpe" => (
                Brand::AsusRog,
                ProtocolKind::AsusRog,
                if wired { 0x1B63 } else { 0x1B65 },
                SensorKind::Native,
                "ROG Harpe Ace Mini (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "egg_we" | "op1we" => (
                Brand::EndgameGear,
                ProtocolKind::EndgameGear,
                if wired { 0x1962 } else { 0x1961 },
                SensorKind::Native,
                "Endgame Gear OP1we (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "egg_4k" | "op1w" => (
                Brand::EndgameGear,
                ProtocolKind::EndgameGear,
                0x1970,
                SensorKind::Native,
                "Endgame Gear OP1w 4k v2 (simulated read-only)",
                None,
                vec![],
            ),
            "vaxee" | "vaxee_v2" | "vaxee_v3" => (
                Brand::Vaxee,
                ProtocolKind::Vaxee,
                if wired { 0x1014 } else { 0x2002 },
                SensorKind::Native,
                "VAXEE NP-01S V3 Wireless (simulated)",
                None,
                vec![400, 800, 1600, 3200],
            ),
            "vaxee_gen1" => (
                Brand::Vaxee,
                ProtocolKind::Vaxee,
                0x1003,
                SensorKind::Native,
                "VAXEE XE Wireless (simulated driverless)",
                None,
                vec![],
            ),
            "ninjutso" | "sora" => (
                Brand::Ninjutso,
                ProtocolKind::Ninjutso,
                if wired { 0xAE11 } else { 0xAE1C },
                SensorKind::Native,
                "Ninjutso Sora V2 (simulated read-only)",
                None,
                vec![],
            ),
            _ => (
                Brand::Pulsar,
                ProtocolKind::Compx17,
                if wired { 0x7602 } else { 0x5504 },
                SensorKind::Pulsar3955,
                "Pulsar TenZ 2.0 Mini Misty Blue (simulated)",
                Some((87, 107)),
                vec![400, 800, 1600, 3200, 6400, 12800],
            ),
        };
    let spec = DeviceSpec {
        vid: match (brand, protocol) {
            (Brand::Pulsar, _) => 0x3710,
            (Brand::Atk, _) => 0x373B,
            (Brand::Scyrox, ProtocolKind::Scyrox64) => 0x395A,
            (Brand::Scyrox, _) => 0x3554,
            (Brand::Wlmouse, _) => 0x36A7,
            (Brand::Lamzu, ProtocolKind::Compx17) => 0x3554,
            (Brand::Lamzu, _) => 0x37B0,
            (Brand::Zowie, _) => 0x04A5,
            (Brand::Mchose, _) if pid == 0x1020 => 0x5253,
            (Brand::Mchose, _) => 0x3837,
            (Brand::Razer, _) => 0x1532,
            (Brand::Logitech, _) => 0x046D,
            (Brand::Vgn, _) => 0x3554,
            (Brand::Finalmouse, _) => 0x361D,
            (Brand::Rapoo, _) => 0x24AE,
            (Brand::AsusRog, _) => 0x0B05,
            (Brand::EndgameGear, _) => 0x3367,
            (Brand::Vaxee, _) => 0x3057,
            (Brand::Ninjutso, _) => 0x1915,
        },
        pid,
        default_name: name,
        brand,
        connection: if wired {
            ConnectionMode::Wired
        } else {
            ConnectionMode::Wireless
        },
        protocol,
        default_sensor: sensor,
    };
    let max_hz = match (protocol, wired) {
        (ProtocolKind::Scyrox64 | ProtocolKind::Nordic54, _) => 8000,
        (ProtocolKind::Compx17, true) => 1000,
        (ProtocolKind::Compx17, false) => 8000,
        (ProtocolKind::Wlmouse | ProtocolKind::Wlmouse4k, _) => {
            crate::registry::wlmouse_max_polling_hz(pid, spec.connection)
        }
        (ProtocolKind::Lamzu | ProtocolKind::Mchose, false) => 8000,
        (ProtocolKind::Lamzu | ProtocolKind::Mchose, true) => 1000,
        (ProtocolKind::Razer | ProtocolKind::Logitech | ProtocolKind::Zowie, _) => 1000,
        (ProtocolKind::Finalmouse, _) => 8000,
        (ProtocolKind::Rapoo, _) => 4000,
        (ProtocolKind::AsusRog | ProtocolKind::EndgameGear | ProtocolKind::Ninjutso, _) => 1000,
        (ProtocolKind::Vaxee, false) => 4000,
        (ProtocolKind::Vaxee, true) => 1000,
    };
    let lod_multi = (protocol == ProtocolKind::Wlmouse).then_some(sensor == SensorKind::Wlmouse50k);
    let wl_dpi_max = (protocol == ProtocolKind::Wlmouse).then_some(match sensor {
        SensorKind::Wlmouse50k => 50_000,
        SensorKind::Wlmouse26k => 26_000,
        _ => 30_000,
    });
    let default_polling = match (brand, protocol, wired) {
        (Brand::Pulsar, ProtocolKind::Compx17, false) => 1000,
        _ if max_hz >= 2000 => 2000,
        _ => 1000,
    };
    let (sensor_mode, turbo_20k, atk_perf_marker_ok) = match (brand, protocol, sensor, wired) {
        (Brand::Pulsar, ProtocolKind::Compx17, _, true) => {
            (Some(SensorMode::Corded), Some(false), false)
        }
        (Brand::Pulsar, ProtocolKind::Compx17, _, false) => {
            (Some(SensorMode::LowPower), Some(false), false)
        }
        (Brand::Scyrox, ProtocolKind::Compx17, SensorKind::Scyrox3955, _) => {
            (Some(SensorMode::Standard), Some(false), false)
        }
        (Brand::Scyrox, ProtocolKind::Compx17, _, _) => (Some(SensorMode::Standard), None, false),
        (Brand::Scyrox, ProtocolKind::Scyrox64, _, _) => {
            (Some(SensorMode::Standard), Some(false), false)
        }
        (Brand::Atk, ProtocolKind::Compx17, _, _) => {
            (Some(SensorMode::Standard), Some(false), true)
        }
        (Brand::Atk, ProtocolKind::Nordic54, _, _) => {
            (Some(SensorMode::Standard), Some(false), false)
        }
        (Brand::Wlmouse, ProtocolKind::Wlmouse, _, _) => {
            (Some(SensorMode::Standard), Some(false), false)
        }
        (Brand::Wlmouse, ProtocolKind::Wlmouse4k, _, _) => {
            (Some(SensorMode::HighSpeed), None, false)
        }
        _ => (None, None, false),
    };
    let mchose_blob = (protocol == ProtocolKind::Mchose && pid == 0x1020).then(|| {
        let mut b = [0u8; 64];
        b[1] = 0x21;
        b[2] = 0x21;
        b[4..6].copy_from_slice(&400u16.to_le_bytes());
        b[6..8].copy_from_slice(&800u16.to_le_bytes());
        b[8..10].copy_from_slice(&1600u16.to_le_bytes());
        b[10..12].copy_from_slice(&3200u16.to_le_bytes());
        b[16] = 4;
        b[17] = 0x11;
        b[18] = 4;
        b[19] = 5;
        b
    });
    let logi_onboard = matches!(
        sensor_arg.map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("logitech_onboard" | "logi_onboard")
    );
    let info = DriverInfo {
        detected_model: Some(name),
        active_dpi: if stages.is_empty() { None } else { Some(800) },
        active_dpi_stage: if stages.is_empty() {
            None
        } else {
            Some(if stages.len() >= 2 { 2 } else { 1 })
        },
        dpi_stages: if stages.is_empty() {
            None
        } else {
            Some(stages)
        },
        polling_rate_hz: if protocol == ProtocolKind::Zowie {
            None
        } else {
            Some(default_polling)
        },
        lod_mm: if matches!(
            protocol,
            ProtocolKind::Zowie | ProtocolKind::Razer | ProtocolKind::Logitech
        ) {
            None
        } else {
            Some(
                if sensor == SensorKind::Wlmouse26k || sensor == SensorKind::Lamzu3395 {
                    1.0
                } else {
                    0.7
                },
            )
        },
        sleep_secs: if matches!(protocol, ProtocolKind::Zowie | ProtocolKind::Logitech) {
            None
        } else if protocol == ProtocolKind::Razer || protocol == ProtocolKind::Mchose {
            Some(300)
        } else {
            Some(30)
        },
        debounce_ms: if matches!(
            protocol,
            ProtocolKind::Zowie | ProtocolKind::Razer | ProtocolKind::Logitech
        ) {
            None
        } else {
            Some(4)
        },
        motion_sync: (!matches!(
            protocol,
            ProtocolKind::Zowie | ProtocolKind::Razer | ProtocolKind::Logitech
        ))
        .then_some(false),
        angle_snapping: (!matches!(
            protocol,
            ProtocolKind::Zowie | ProtocolKind::Razer | ProtocolKind::Logitech
        ))
        .then_some(false),
        ripple_control: (!matches!(
            protocol,
            ProtocolKind::Zowie | ProtocolKind::Razer | ProtocolKind::Logitech
        ))
        .then_some(false),
        sensor_mode,
        turbo_20k,
        atk_perf_marker_ok,
        active_profile: Some(1),
        sensor_kind: Some(sensor),
        max_polling_rate_hz: Some(max_hz),
        cid_mid,
        wlmouse_lod_mode: (protocol == ProtocolKind::Wlmouse).then_some(
            if sensor == SensorKind::Wlmouse50k {
                3
            } else {
                0
            },
        ),
        wlmouse_lod_multi: lod_multi,
        wlmouse_dpi_max: wl_dpi_max,
        mchose_config_blob: mchose_blob,
        razer_tid: (protocol == ProtocolKind::Razer).then_some(0x1F),
        logi_onboard_locked: logi_onboard,
        logi_dpi_min: (protocol == ProtocolKind::Logitech).then_some(100),
        logi_dpi_max: (protocol == ProtocolKind::Logitech).then_some(32_000),
        logi_dpi_step: (protocol == ProtocolKind::Logitech).then_some(50),
        logi_report_rates: if protocol == ProtocolKind::Logitech {
            vec![125, 250, 500, 1000]
        } else {
            Vec::new()
        },
        asus_dpi_colors: (protocol == ProtocolKind::AsusRog).then_some([
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 0],
        ]),
        asus_power_tail: (protocol == ProtocolKind::AsusRog).then_some([20, 1, 0]),
        egg_is_gen1_we: protocol == ProtocolKind::EndgameGear && pid != 0x1970,
        vaxee_mouse_pid: (protocol == ProtocolKind::Vaxee).then_some(if pid == 0x2002 {
            0x1014
        } else {
            pid
        }),
        vaxee_perf_mode: (protocol == ProtocolKind::Vaxee).then_some(true),
        ..Default::default()
    };
    (spec, info)
}

fn run_set_dry_run(args: &[String], lang: Lang) -> ExitCode {
    let mut sensor_override: Option<String> = None;
    let mut force_wired = false;
    let mut kv_tokens: Vec<&str> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--set-dry-run" => {}
            "--wired" => force_wired = true,
            "--sensor" if i + 1 < args.len() => {
                sensor_override = Some(args[i + 1].clone());
                i += 1;
            }
            tok if tok.contains('=') => kv_tokens.push(tok),
            other => {
                eoutln!("--set-dry-run: unexpected arg `{other}`");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    // Prefer live connected CompX17 mouse (read-only query) unless `--sensor` explicitly requested.
    let (spec, info, source) = if sensor_override.is_none() && !force_wired {
        let custom = load_custom_devices_next_to_exe();
        let mut colls = enumerate_hid();
        colls.sort_by_key(|c| {
            resolve_device(c.vid, c.pid, &custom)
                .map(|r| collection_priority(c, &r.spec))
                .unwrap_or(1)
        });
        let mut live: Option<(DeviceSpec, DriverInfo)> = None;
        let mut seen = Vec::new();
        for c in &colls {
            let Some(resolved) = resolve_device(c.vid, c.pid, &custom) else {
                continue;
            };
            if !collection_matches(c, &resolved.spec) {
                continue;
            }
            let dk = collection_dedup_key(c, &resolved.spec);
            if seen.iter().any(|k| k == &dk) {
                continue;
            }
            seen.push(dk);
            for slot in poll_endpoint_devices(c, &colls, &resolved.spec, true) {
                if matches!(slot.battery, Ok(ref b) if b.online)
                    && let Some((di, _)) = slot.driver
                {
                    live = Some((resolved.spec, di));
                    break;
                }
            }
            if live.is_some() {
                break;
            }
        }
        if let Some((s, d)) = live {
            (s, d, "live HID (read-only)")
        } else {
            let (s, d) = synthetic_dry_run_profile(None, false);
            (s, d, "simulated TenZ 2.0 (no live mouse)")
        }
    } else {
        let (s, d) = synthetic_dry_run_profile(sensor_override.as_deref(), force_wired);
        (s, d, "simulated profile")
    };

    let caps = write_capabilities(&spec, &info);
    let model = info.detected_model.unwrap_or(spec.default_name);
    let default_stage = info.active_dpi_stage.unwrap_or(2);
    outln!("=== Dry-Run Write Verification (--set-dry-run, NO packets sent) ===");
    outln!(
        "  Target : {model} ({:?} | {:?} | {} | source: {source})",
        spec.protocol,
        info.sensor_kind.unwrap_or(spec.default_sensor),
        spec.connection.label(lang)
    );
    outln!(
        "  Caps   : writable={} | DPI {}..={} (btn step {}, fine {:?}) | polling={:?} | LOD={:?} (0.1mm)",
        caps.writable,
        caps.dpi_min,
        caps.dpi_max,
        caps.dpi_button_step,
        caps.dpi_fine_step,
        caps.polling_rates,
        caps.lod_tenths_mm
    );
    outln!(
        "  Perf   : modes={:?} (lock={:?}) | turbo_20k={} (links_perf={})",
        caps.sensor_modes,
        caps.sensor_mode_lock,
        caps.can_turbo_20k,
        caps.turbo_links_perf_mode
    );

    if kv_tokens.is_empty() {
        kv_tokens = vec![
            "stage=2",
            "dpi=810",
            "polling=2000",
            "lod=0.7",
            "sleep=30",
            "debounce=4",
            "ms=on",
            "angle=off",
            "ripple=off",
        ];
        outln!("  (No key=value args supplied; showing sample suite for all 7 controls)");
    }

    let mut had_error = false;
    for tok in kv_tokens {
        match parse_dry_run_param(tok, default_stage) {
            Ok(param) => match plan_write(&spec, &info, param) {
                Ok(planned) => {
                    outln!();
                    outln!(
                        "  [OK] {tok} -> {} (reconnect_delay={})",
                        planned.summary,
                        planned.needs_reconnect_delay
                    );
                    for (idx, frame) in planned.frames.iter().enumerate() {
                        let bytes = frame.as_slice();
                        let sum = bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b));
                        outln!(
                            "       Frame #{}: [{}B] {}  (sum=0x{:02X})",
                            idx + 1,
                            bytes.len(),
                            format_hex(bytes),
                            sum
                        );
                    }
                }
                Err(err) => {
                    had_error = true;
                    eoutln!("  [REJECTED] {tok} -> {err}");
                }
            },
            Err(err) => {
                had_error = true;
                eoutln!("  [PARSE ERR] {tok} -> {err}");
            }
        }
    }

    if had_error {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn run_verify_write(args: &[String], lang: Lang) -> ExitCode {
    let kv_tokens: Vec<&str> = args
        .iter()
        .filter(|a| a.as_str() != "--verify-write")
        .map(String::as_str)
        .collect();
    if kv_tokens.is_empty() {
        eoutln!("--verify-write requires at least one key=value (e.g. --verify-write stage=2)");
        return ExitCode::FAILURE;
    }

    let custom = load_custom_devices_next_to_exe();
    let mut colls = enumerate_hid();
    colls.sort_by_key(|c| {
        resolve_device(c.vid, c.pid, &custom)
            .map(|r| collection_priority(c, &r.spec))
            .unwrap_or(1)
    });
    let mut target: Option<(HidCollection, DeviceSpec, u8, DriverInfo)> = None;
    let mut seen_dedup = Vec::new();
    for c in &colls {
        let Some(resolved) = resolve_device(c.vid, c.pid, &custom) else {
            continue;
        };
        if !collection_matches(c, &resolved.spec) {
            continue;
        }
        let dk = collection_dedup_key(c, &resolved.spec);
        if seen_dedup.iter().any(|k| k == &dk) {
            continue;
        }
        seen_dedup.push(dk);
        for slot in poll_endpoint_devices(c, &colls, &resolved.spec, true) {
            if matches!(slot.battery, Ok(ref b) if b.online)
                && let Some((di, _)) = slot.driver
            {
                target = Some((c.clone(), resolved.spec, slot.device_index, di));
                break;
            }
        }
        if target.is_some() {
            break;
        }
    }

    let Some((coll, spec, device_index, mut info)) = target else {
        eoutln!("--verify-write: no online whitelisted mouse detected.");
        return ExitCode::FAILURE;
    };

    let model = info.detected_model.unwrap_or(spec.default_name);
    outln!("=== Live Write Verification (--verify-write) ===");
    outln!(
        "  Target : {model} (VID:{:04X} PID:{:04X} | {:?} | {:?} | {})",
        coll.vid,
        coll.pid,
        spec.protocol,
        info.sensor_kind.unwrap_or(spec.default_sensor),
        spec.connection.label(lang)
    );

    let mut had_error = false;
    for tok in kv_tokens {
        let default_stage = info.active_dpi_stage.unwrap_or(1);
        let param = match parse_dry_run_param(tok, default_stage) {
            Ok(p) => p,
            Err(err) => {
                had_error = true;
                eoutln!("  [PARSE ERR] {tok}: {err}");
                continue;
            }
        };
        outln!();
        outln!("  -> Writing `{tok}` ({param:?})...");
        match write_param_with_trace_slot(&coll, &colls, &spec, device_index, &info, param) {
            Ok(report) => {
                outln!("     Plan     : {}", report.planned.summary);
                for (idx, step) in report.steps.iter().enumerate() {
                    outln!(
                        "     TX #{} ({} attempt(s), ack_matched={}): [{}B] {}",
                        idx + 1,
                        step.attempts,
                        step.ack_matched,
                        step.tx.as_slice().len(),
                        format_hex(step.tx.as_slice())
                    );
                    if step.rx_frames.is_empty() {
                        outln!("       RX: (none — timed out)");
                    } else {
                        for (ms, rx) in &step.rx_frames {
                            let bytes = rx.as_slice();
                            let sum = bytes.iter().fold(0u8, |a, &b| a.wrapping_add(b));
                            outln!(
                                "       RX +{ms}ms [{}B] {} (sum=0x{sum:02X})",
                                bytes.len(),
                                format_hex(bytes)
                            );
                        }
                    }
                }
                if let Some(ack_err) = &report.ack_error {
                    outln!("     ACK note : {ack_err}");
                }
                outln!("     Readback : matched={}", report.readback_matched);
                if let Some(fresh) = report.readback_info {
                    outln!(
                        "       DPI={:?} (stage {:?}) | Polling={:?} Hz | LOD={:?} mm | Sleep={:?}s | Debounce={:?}ms | MS={:?} Angle={:?} Ripple={:?} | Perf={:?} 20K={:?}",
                        fresh.active_dpi,
                        fresh.active_dpi_stage,
                        fresh.polling_rate_hz,
                        fresh.lod_mm,
                        fresh.sleep_secs,
                        fresh.debounce_ms,
                        fresh.motion_sync,
                        fresh.angle_snapping,
                        fresh.ripple_control,
                        fresh.sensor_mode,
                        fresh.turbo_20k
                    );
                    info = fresh;
                }
                if !report.readback_matched {
                    had_error = true;
                }
            }
            Err(err) => {
                had_error = true;
                eoutln!("     [FAILED] {err}");
            }
        }
    }

    if had_error {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(
        process: windows::Win32::Foundation::HANDLE,
        ppsmem_counters: *mut ProcessMemoryCountersEx,
        cb: u32,
    ) -> i32;
    fn GetProcessHandleCount(
        process: windows::Win32::Foundation::HANDLE,
        pdw_handle_count: *mut u32,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetGuiResources(process: windows::Win32::Foundation::HANDLE, ui_flags: u32) -> u32;
}

fn sample_mem_line(label: &str) {
    use windows::Win32::System::Threading::GetCurrentProcess;
    let h = unsafe { GetCurrentProcess() };
    let mut pmc = ProcessMemoryCountersEx {
        cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        ..Default::default()
    };
    let mut handles = 0u32;
    unsafe {
        let _ = K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb);
        let _ = GetProcessHandleCount(h, &mut handles);
    }
    let gdi = unsafe { GetGuiResources(h, 0) };
    let user = unsafe { GetGuiResources(h, 1) };
    outln!(
        "  {label:<30} | WS={:7.1} KB | Priv={:6.1} KB | PeakWS={:7.1} KB | GDI={gdi:3} | USR={user:3} | Hnd={handles:3}",
        pmc.working_set_size as f64 / 1024.0,
        pmc.private_usage as f64 / 1024.0,
        pmc.peak_working_set_size as f64 / 1024.0,
    );
}

fn pump_pending_messages(ms: u64) {
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    let end = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    loop {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_mem_diag(lang: Lang) -> ExitCode {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::UpdateWindow;

    icon::enable_per_monitor_dpi_v2();
    outln!("=== BatteryHub Memory & GDI Diagnostics (--mem-diag) ===");
    sample_mem_line("0. Process startup");

    // 1. Simulate widget render + HID enumeration (same as idle tray startup)
    let slots = [
        widget_render::WidgetSlot {
            device_key: "addr_aabbcc".to_string(),
            short_name: "TenZ".to_string(),
            visual: icon::IconVisualState {
                percent: Some(86),
                charging: false,
                sleeping: false,
            },
            tooltip: "Pulsar TenZ 2.0: 86%".to_string(),
        },
        widget_render::WidgetSlot {
            device_key: "395a_000d".to_string(),
            short_name: "V8s".to_string(),
            visual: icon::IconVisualState {
                percent: Some(64),
                charging: false,
                sleeping: false,
            },
            tooltip: "Scyrox V8s: 64%".to_string(),
        },
    ];
    let _surf = widget_render::render_multi_widget_surface(
        &slots,
        settings::WidgetSize::Large,
        144,
        48,
        false,
        None,
    );
    drop(_surf);
    sample_mem_line("1a. After widget 4x render");

    let colls = enumerate_hid();
    let coll_count = colls.len();
    drop(colls);
    sample_mem_line(&format!("1b. After HID enum ({coll_count})"));

    // 2. Open Flyout (Devices view), paint, then switch to Preferences view & paint
    let (spec, drv) = synthetic_dry_run_profile(Some("3955"), false);
    let caps = write_capabilities(&spec, &drv);
    let make_cards = || {
        vec![flyout::FlyoutCard {
            device_key: "addr_aabbcc".to_string(),
            hid_path: None,
            device_index: 0xFF,
            vid_pid: (spec.vid, spec.pid),
            protocol: spec.protocol,
            name: "Pulsar TenZ 2.0 Mini".to_string(),
            percent: Some(86),
            voltage_mv: Some(4080),
            charging: false,
            online: true,
            connection: spec.connection,
            loading_driver: false,
            driver: Some(drv.clone()),
            caps: caps.clone(),
        }]
    };
    let anchor = windows::Win32::Foundation::RECT {
        left: 1200,
        top: 980,
        right: 1280,
        bottom: 1028,
    };
    let prefs = flyout::FlyoutPrefs {
        display_mode: settings::DisplayMode::TaskbarWidget,
        widget_size: settings::WidgetSize::Large,
        poll_interval_mins: 5,
        language: lang,
        show_sleeping: true,
        autostart: false,
    };

    if let Some(fh) = flyout::open_flyout(
        HWND::default(),
        anchor,
        make_cards(),
        "13:50".to_string(),
        lang,
        flyout::FlyoutView::Devices,
        prefs,
    ) {
        unsafe {
            let _ = UpdateWindow(fh);
        }
        pump_pending_messages(150);
        sample_mem_line("2a. Flyout Devices painted");

        flyout::switch_flyout_view(fh, flyout::FlyoutView::Settings);
        unsafe {
            let _ = UpdateWindow(fh);
        }
        pump_pending_messages(150);
        sample_mem_line("2b. Flyout Settings");

        flyout::close_flyout(fh);
        pump_pending_messages(150);
        tray::trim_working_set();
    }
    sample_mem_line("3a. Right after Flyout close");
    std::thread::sleep(std::time::Duration::from_secs(5));
    pump_pending_messages(50);
    sample_mem_line("3b. 5s after Flyout close");

    // 4. 10 consecutive open -> paint -> Settings -> close cycles
    for _ in 0..10 {
        if let Some(fh) = flyout::open_flyout(
            HWND::default(),
            anchor,
            make_cards(),
            "13:51".to_string(),
            lang,
            flyout::FlyoutView::Devices,
            prefs,
        ) {
            unsafe {
                let _ = UpdateWindow(fh);
            }
            pump_pending_messages(40);
            flyout::switch_flyout_view(fh, flyout::FlyoutView::Settings);
            unsafe {
                let _ = UpdateWindow(fh);
            }
            pump_pending_messages(40);
            flyout::close_flyout(fh);
            pump_pending_messages(40);
            tray::trim_working_set();
        }
    }
    sample_mem_line("4. After 10x open/close");
    ExitCode::SUCCESS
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
    let lang = AppSettings::load_file(&default_settings_path()).language;

    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage(lang);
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
        run_probe(show_all, lang);
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|a| a == "--once") {
        let verbose_raw = args.iter().any(|a| a == "--raw");
        run_once(verbose_raw, lang);
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|a| a == "--set-dry-run") {
        return run_set_dry_run(&args, lang);
    }

    if args.iter().any(|a| a == "--verify-write") {
        return run_verify_write(&args, lang);
    }

    if args.iter().any(|a| a == "--mem-diag") {
        return run_mem_diag(lang);
    }

    eoutln!(
        "{}: {}",
        i18n::strings(lang).cli_unknown_args,
        args.join(" ")
    );
    outln!();
    print_usage(lang);
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SensorMode;

    #[test]
    fn parses_dry_run_perf_and_turbo_params_and_plans_across_four_protocols() {
        assert_eq!(
            parse_dry_run_param("perf=lp", 2).unwrap(),
            WriteParam::SensorMode(SensorMode::LowPower)
        );
        assert_eq!(
            parse_dry_run_param("mode=standard", 2).unwrap(),
            WriteParam::SensorMode(SensorMode::Standard)
        );
        assert_eq!(
            parse_dry_run_param("sensor_mode=high", 2).unwrap(),
            WriteParam::SensorMode(SensorMode::HighSpeed)
        );
        assert_eq!(
            parse_dry_run_param("performance=competitive", 2).unwrap(),
            WriteParam::SensorMode(SensorMode::Competitive)
        );
        assert_eq!(
            parse_dry_run_param("perf=20k", 2).unwrap(),
            WriteParam::SensorMode(SensorMode::Extreme)
        );
        assert_eq!(
            parse_dry_run_param("turbo=on", 2).unwrap(),
            WriteParam::Turbo20k(true)
        );
        assert_eq!(
            parse_dry_run_param("20k=off", 2).unwrap(),
            WriteParam::Turbo20k(false)
        );
        assert!(parse_dry_run_param("perf=bogus", 2).is_err());
        assert!(parse_dry_run_param("turbo=maybe", 2).is_err());

        // 1. Pulsar 3955 wireless @ 1000 Hz -> both perf and turbo plan valid 17B frames
        let (spec_p, info_p) = synthetic_dry_run_profile(Some("3955"), false);
        assert!(
            plan_write(
                &spec_p,
                &info_p,
                WriteParam::SensorMode(SensorMode::LowPower)
            )
            .is_ok()
        );
        assert!(plan_write(&spec_p, &info_p, WriteParam::Turbo20k(true)).is_ok());

        // Pulsar 3955 wireless @ 1000 Hz + 20K ON -> perf locked to Corded, turbo=off still plans cleanly
        let mut info_p_20k = info_p.clone();
        info_p_20k.turbo_20k = Some(true);
        info_p_20k.sensor_mode = Some(SensorMode::Corded);
        assert!(
            plan_write(
                &spec_p,
                &info_p_20k,
                WriteParam::SensorMode(SensorMode::LowPower)
            )
            .is_err()
        );
        assert!(plan_write(&spec_p, &info_p_20k, WriteParam::Turbo20k(false)).is_ok());

        // Pulsar 3955 wireless @ 2000 Hz + 20K OFF -> perf locked to Corded
        let mut info_p_2k = info_p;
        info_p_2k.polling_rate_hz = Some(2000);
        info_p_2k.sensor_mode = Some(SensorMode::Corded);
        assert!(
            plan_write(
                &spec_p,
                &info_p_2k,
                WriteParam::SensorMode(SensorMode::HighSpeed)
            )
            .is_err()
        );

        // Pulsar 3955 wired -> perf rejected (AutoCorded), turbo still plans cleanly
        let (spec_pw, info_pw) = synthetic_dry_run_profile(Some("3955"), true);
        assert!(
            plan_write(
                &spec_pw,
                &info_pw,
                WriteParam::SensorMode(SensorMode::LowPower)
            )
            .is_err()
        );
        assert!(plan_write(&spec_pw, &info_pw, WriteParam::Turbo20k(true)).is_ok());

        // 2. Scyrox64 -> perf (0x12) & turbo (0x27 len=0) plan valid 64B frames
        let (spec_s64, info_s64) = synthetic_dry_run_profile(Some("scyrox64"), false);
        assert!(
            plan_write(
                &spec_s64,
                &info_s64,
                WriteParam::SensorMode(SensorMode::Competitive)
            )
            .is_ok()
        );
        assert!(plan_write(&spec_s64, &info_s64, WriteParam::Turbo20k(true)).is_ok());

        // 3. Nordic54 -> perf=extreme & turbo=on both plan cmd 31 code 5; turbo=off plans code 0
        let (spec_n54, info_n54) = synthetic_dry_run_profile(Some("nordic54"), false);
        assert!(
            plan_write(
                &spec_n54,
                &info_n54,
                WriteParam::SensorMode(SensorMode::Extreme)
            )
            .is_ok()
        );
        assert!(plan_write(&spec_n54, &info_n54, WriteParam::Turbo20k(true)).is_ok());
        assert!(plan_write(&spec_n54, &info_n54, WriteParam::Turbo20k(false)).is_ok());

        // ATK CompX F1 Ultimate 2.0 `(1,8)` -> turbo=on plans 0x00B5 6B mode 2
        let (spec_atk, info_atk) = synthetic_dry_run_profile(Some("atk"), false);
        assert!(plan_write(&spec_atk, &info_atk, WriteParam::Turbo20k(true)).is_ok());
        // Unverified ATK `(1,59)` -> strictly read-only, rejects turbo=on
        let (spec_atk_unv, info_atk_unv) = synthetic_dry_run_profile(Some("atk3955"), false);
        assert!(plan_write(&spec_atk_unv, &info_atk_unv, WriteParam::Turbo20k(true)).is_err());

        // 4. WLmouse V2 -> turbo=on from Standard produces 2-frame linked sequence
        let (spec_wl, info_wl) = synthetic_dry_run_profile(Some("wlmouse_v2"), false);
        let wl_plan = plan_write(&spec_wl, &info_wl, WriteParam::Turbo20k(true)).unwrap();
        assert_eq!(wl_plan.frames.len(), 2);

        // 5. WLmouse Gen.1 4K -> strictly read-only, rejects perf writes
        let (spec_4k, info_4k) = synthetic_dry_run_profile(Some("wlmouse4k"), false);
        assert!(
            plan_write(
                &spec_4k,
                &info_4k,
                WriteParam::SensorMode(SensorMode::HighSpeed)
            )
            .is_err()
        );

        // 6. Five new mainstream brands dry-run verification:
        // LAMZU Aurora Inca 8K (writable) & LAMZU 3554 1K (1000 Hz ceiling)
        let (spec_lamzu, info_lamzu) = synthetic_dry_run_profile(Some("lamzu"), false);
        assert!(plan_write(&spec_lamzu, &info_lamzu, WriteParam::PollingRateHz(4000)).is_ok());
        let (spec_l3554, info_l3554) = synthetic_dry_run_profile(Some("lamzu3554"), false);
        assert!(plan_write(&spec_l3554, &info_l3554, WriteParam::PollingRateHz(1000)).is_ok());
        assert!(plan_write(&spec_l3554, &info_l3554, WriteParam::PollingRateHz(4000)).is_err());

        // ZOWIE DW 4K -> driverless read-only rejects all writes
        let (spec_zw, info_zw) = synthetic_dry_run_profile(Some("zowie"), false);
        assert!(plan_write(&spec_zw, &info_zw, WriteParam::PollingRateHz(1000)).is_err());

        // MCHOSE L7 Ultra (writable) vs MCHOSE G3 V2 (strictly isolated read-only)
        let (spec_mch, info_mch) = synthetic_dry_run_profile(Some("mchose"), false);
        assert!(plan_write(&spec_mch, &info_mch, WriteParam::PollingRateHz(4000)).is_ok());
        let (spec_g3, info_g3) = synthetic_dry_run_profile(Some("mchose_g3"), false);
        assert!(plan_write(&spec_g3, &info_g3, WriteParam::PollingRateHz(1000)).is_err());

        // Razer DeathAdder V3 Pro: verified 500 Hz OK, unverified 4000 Hz rejected
        let (spec_rz, info_rz) = synthetic_dry_run_profile(Some("razer"), false);
        let rz_plan = plan_write(&spec_rz, &info_rz, WriteParam::PollingRateHz(500)).unwrap();
        assert_eq!(rz_plan.frames[0].as_slice().len(), 91);
        assert!(plan_write(&spec_rz, &info_rz, WriteParam::PollingRateHz(4000)).is_err());

        // Logitech Host session (writable) vs Onboard 0x8100 mode (strictly locked read-only)
        let (spec_lg, info_lg) = synthetic_dry_run_profile(Some("logitech"), false);
        assert!(plan_write(&spec_lg, &info_lg, WriteParam::PollingRateHz(500)).is_ok());
        let (spec_lgo, info_lgo) = synthetic_dry_run_profile(Some("logitech_onboard"), false);
        assert!(plan_write(&spec_lgo, &info_lgo, WriteParam::PollingRateHz(500)).is_err());
    }
}
