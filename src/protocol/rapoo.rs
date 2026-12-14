//! Rapoo native HID protocol (`VID 0x24AE`), strictly isolated into 4 sub-protocols:
//!
//! 1. **Config Channel (`0xBA`, `0xFF00:0x000E`, 32B Output + `HidD_GetInputReport`)**:
//!    VT9 Pro (`1205` wireless / `4405` wired) & compatible models. Supports `0xAA` battery/charging
//!    and `0xA4` register read (DPI, polling rate, MotionSync, debounce, sleep, angle snap, ripple),
//!    with fallback to `0xFF0B:0x0104` Feature `0x2A` battery when idle. Kept read-only
//!    (`ReadOnlySubmodel`) because `0xA5` writes require hardware-verified reserved-byte handling.
//! 2. **Passive Push `BB B0` (`0xFF00:0x0002`, 7B Input)**:
//!    1K/4K dongles (`185A`, `1200`, `1215`, `1233`, `1244`, `1601`, `1211`, `1235`, `1870`).
//!    Reads with strict short non-blocking timeout (`<= 160 ms`) so idle mice never stall polling.
//! 3. **Passive Push Report `0x07` (`0xFF00:0x0002`, >=9B / 19B Input)**:
//!    Gen2 / V2 / VT7 (`1413/4613`, `1417/4617`, `1410..14A9`, `1B06/1B0C/1B20`, `4610..46A5`).
//!    Strict short timeout (`<= 160 ms`); rejects `0%` (and VT7 `1%` placeholder) to protect cache.
//! 4. **VT3SE (`189F`)**:
//!    Feature `0x00` trigger `[0x00, 0x80, 0x01, 0, 0, 0, 0, 0, 0x7E]` on `0xFF02:0x0001` ->
//!    Input `[0x06, 0x56, pct]` on `0xFF01:0x0001` (rejects `0%`).

use std::thread;
use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PolledSlot, ProtocolError, RawFrame, ReadOnlyNotice, WriteCaps,
};
use crate::registry::{ConnectionMode, DeviceSpec, VID_RAPOO};

const REPORT_CONFIG: u8 = 0xBA;
const REPORT_STATUS_FEATURE: u8 = 0x2A;
const REPORT_PASSIVE_07: u8 = 0x07;
const CMD_READ: u8 = 0xA4;
const CMD_BATTERY: u8 = 0xAA;
const STATUS_OK: u8 = 0x01;
const CONN_WIRED: u8 = 0xFF;
const CONN_RECEIVER: u8 = 0xA5;

const ADDR_PERFORMANCE: u32 = 0x0880;
const ADDR_SENSOR: u32 = 0x0884;
const ADDR_DPI_X: u32 = 0x0888;
const ADDR_ACTIVE_STAGE: u32 = 0x0898;
const ADDR_TIMING: u32 = 0x08C0;

const DEBOUNCE_TABLE_MS: [u8; 7] = [1, 2, 4, 8, 16, 24, 32];
const FLAG_ANGLE_SNAP_OFF: u8 = 0x01;
const FLAG_RIPPLE_OFF: u8 = 0x02;

/// Short non-blocking listen budget for passive push channels (`BB B0` / `0x07`).
const PASSIVE_LISTEN_MS: u64 = 160;
const VT3SE_PID: u16 = 0x189F;
const VT3SE_TRIGGER: [u8; 9] = [0x00, 0x80, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7E];

/// Maps known Rapoo wired PIDs to their paired wireless receiver PID for unified battery caching.
pub fn canonical_key_for_pid(pid: u16) -> String {
    let base = match pid {
        0x4405 => 0x1205,
        0x4610..=0x4623 => pid - 0x3200,
        0x4644 => 0x1444,
        0x4660..=0x4666 => pid - 0x3200,
        0x46A5 => 0x14A5,
        0x4B06 => 0x1B06,
        _ => pid,
    };
    format!("{VID_RAPOO:04x}_{base:04x}")
}

/// Collection matcher covering all 4 Rapoo sub-protocols cleanly.
pub fn collection_matches(coll: &HidCollection, spec: &DeviceSpec) -> bool {
    if spec.pid == VT3SE_PID {
        return coll.usage_page == 0xFF01 && coll.usage == 0x0001 && coll.input_len >= 3;
    }
    // A. Config channel `0xBA` (`FF00:000E`, 32B)
    if coll.usage_page == 0xFF00
        && coll.usage == 0x000E
        && coll.output_len >= 32
        && coll.input_len >= 32
    {
        return true;
    }
    // A-fallback: Status Feature `0x2A` (`FF0B:0x0104`, >= 10B)
    if coll.usage_page == 0xFF0B && coll.usage == 0x0104 && coll.feature_len >= 10 {
        return true;
    }
    // B/C. Passive Push (`FF00:0002`, 7B `BB B0` or >=9B Report `0x07`)
    coll.usage_page == 0xFF00 && coll.usage == 0x0002 && coll.input_len >= 7
}

/// Priority when a single Rapoo device exposes multiple collections (`0xBA` > `0x2A` > passive push).
pub const fn collection_priority(coll: &HidCollection) -> u8 {
    if coll.usage_page == 0xFF00 && coll.usage == 0x000E {
        0
    } else if coll.usage_page == 0xFF0B && coll.usage == 0x0104 {
        1
    } else {
        2
    }
}

/// Builds a 32-byte Rapoo `0xBA` output report (`[0xBA, conn, cmd, len, addr_le32, data...]`).
pub fn build_config_frame(conn: u8, cmd: u8, addr: u32, length: u8, data: &[u8]) -> [u8; 32] {
    let mut frame = [0u8; 32];
    frame[0] = REPORT_CONFIG;
    frame[1] = conn;
    frame[2] = cmd;
    frame[3] = length;
    frame[4..8].copy_from_slice(&addr.to_le_bytes());
    let n = data.len().min(24);
    frame[8..8 + n].copy_from_slice(&data[..n]);
    frame
}

/// Decodes a `0xBA` `GET_REPORT(Input)` reply (handling both with and without leading `0xBA`).
/// Returns `(status, marker, data_slice)` starting at the status byte.
pub fn strip_config_reply(raw: &[u8]) -> Option<&[u8]> {
    let body = if raw.first() == Some(&REPORT_CONFIG) {
        &raw[1..]
    } else {
        raw
    };
    (body.len() >= 4).then_some(body)
}

/// Decodes a `0xAA` battery reply -> `Some((percent, charging))`. Rejects `0%` when not charging.
pub fn parse_config_battery(raw: &[u8]) -> Option<(u8, bool)> {
    let body = strip_config_reply(raw)?;
    let marker = body[1];
    if marker != 1 && marker != 2 {
        return None;
    }
    let pct = body[2];
    let charging = marker == 2;
    if pct > 100 || (pct == 0 && !charging) {
        return None;
    }
    Some((pct, charging))
}

/// Decodes Feature Report `0x2A` (`0xFF0B:0x0104`) battery percentage (`1..=100`).
pub fn parse_feature_2a_battery(raw: &[u8]) -> Option<u8> {
    let off = usize::from(raw.first() == Some(&REPORT_STATUS_FEATURE));
    let pct = *raw.get(off + 8)?;
    (1..=100).contains(&pct).then_some(pct)
}

/// Decodes passive 7-byte `BB B0` input report (`FF00:0002`) -> `Some((percent, charging))`.
/// Strictly rejects `0%` so sleeping/empty frames never overwrite cache.
pub fn parse_passive_bbb0(raw: &[u8]) -> Option<(u8, bool)> {
    if raw.len() >= 7 && raw[0] == 0xBB && raw[1] == 0xB0 && (1..=100).contains(&raw[6]) {
        Some((raw[6], (raw[5] & 0x02) != 0))
    } else {
        None
    }
}

/// Decodes passive Report `0x07` input report (`FF00:0002`) for VT7, VT3 Max Gen2, and Nordic V2.
/// Strictly intercepts `0%` (and VT7 `1%` boot placeholder).
pub fn parse_passive_07(raw: &[u8], pid: u16) -> Option<(u8, bool)> {
    if raw.len() < 9 || raw[0] != REPORT_PASSIVE_07 {
        return None;
    }
    // VT7 Gen-2 (`1413` / `4613`): rejects `0` and `1` placeholder after plug-in.
    if matches!(pid, 0x1413 | 0x4613) {
        if matches!(raw[1] & 0xF0, 0x10 | 0x20) && (2..=100).contains(&raw[8]) {
            return Some((raw[8], (raw[7] & 0x02) != 0));
        }
        return None;
    }
    // VT3 Max Gen-2 (`1417` / `4617`): verify embedded mouse PID `0x4617` at bytes 13..15.
    if matches!(pid, 0x1417 | 0x4617) {
        if raw.len() >= 19
            && raw[7] <= 2
            && (1..=100).contains(&raw[8])
            && u16::from_le_bytes([raw[13], raw[14]]) == 0x4617
        {
            return Some((raw[8], raw[7] == 2));
        }
        return None;
    }
    // Nordic Gen-2 / V2 (`VT3 / VT7 Max / VT3S V2 / VT9 V2 / ...`)
    if (raw[1] & 0x0F) <= 2 && matches!(raw[7], 1 | 2) && (1..=100).contains(&raw[8]) {
        return Some((raw[8], raw[7] == 2));
    }
    None
}

/// Decodes VT3SE (`189F`) input reply `[0x06, 0x56, pct]` (rejects `0%`).
pub fn parse_vt3se_reply(raw: &[u8]) -> Option<u8> {
    if raw.len() >= 3 && raw[0] == 0x06 && raw[1] == 0x56 && (1..=100).contains(&raw[2]) {
        Some(raw[2])
    } else {
        None
    }
}

pub fn decode_polling_rate(code: u8) -> Option<u16> {
    match code {
        0x08 => Some(125),
        0x04 => Some(250),
        0x02 => Some(500),
        0x01 => Some(1000),
        0x84 => Some(2000),
        0x82 => Some(4000),
        0x81 => Some(8000),
        _ => None,
    }
}

fn read_config_block(handle: &HidHandle, conn: u8, addr: u32, len: u8) -> Option<Vec<u8>> {
    let req = build_config_frame(conn, CMD_READ, addr, len, &[]);
    for _round in 0..3 {
        for _attempt in 0..3 {
            if handle.write_report(&req, 150).is_err() {
                return None;
            }
            let start = Instant::now();
            let mut saw_busy = false;
            while start.elapsed() < Duration::from_millis(90) {
                thread::sleep(Duration::from_millis(3));
                let Ok(raw) = handle.get_input_report(REPORT_CONFIG) else {
                    break;
                };
                let Some(body) = strip_config_reply(&raw) else {
                    continue;
                };
                if body[0] != STATUS_OK {
                    saw_busy = true;
                    continue;
                }
                if saw_busy && body.len() >= 4 + usize::from(len) {
                    return Some(body[4..4 + usize::from(len)].to_vec());
                }
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    None
}

fn read_config_battery(handle: &HidHandle, conn: u8) -> Option<(u8, bool, RawFrame)> {
    let req = build_config_frame(conn, CMD_BATTERY, 0, 0, &[]);
    for _round in 0..3 {
        if handle.write_report(&req, 150).is_err() {
            return None;
        }
        for _poll in 0..24 {
            thread::sleep(Duration::from_millis(4));
            if let Ok(raw) = handle.get_input_report(REPORT_CONFIG)
                && let Some((pct, chg)) = parse_config_battery(&raw)
            {
                return Some((pct, chg, RawFrame::from_slice(&raw)));
            }
        }
    }
    None
}

fn read_feature_2a_from_coll(coll: &HidCollection) -> Option<(u8, RawFrame)> {
    let handle = HidHandle::open_feature(coll).ok()?;
    let raw = handle.get_feature(REPORT_STATUS_FEATURE).ok()?;
    let pct = parse_feature_2a_battery(&raw)?;
    Some((pct, RawFrame::from_slice(&raw)))
}

fn listen_passive_nonblocking(
    coll: &HidCollection,
    pid: u16,
) -> Result<BatteryInfo, ProtocolError> {
    let handle = HidHandle::open_read_only(coll).or_else(|_| HidHandle::open_rw(coll))?;
    let deadline = Instant::now() + Duration::from_millis(PASSIVE_LISTEN_MS);
    while Instant::now() < deadline {
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, PASSIVE_LISTEN_MS as u128) as u32;
        match handle.read_report(rem) {
            Ok(frame) => {
                let parsed = if coll.input_len == 7 {
                    parse_passive_bbb0(&frame)
                } else {
                    parse_passive_07(&frame, pid).or_else(|| parse_passive_bbb0(&frame))
                };
                if let Some((pct, chg)) = parsed {
                    return Ok(BatteryInfo {
                        online: true,
                        percent: Some(pct),
                        voltage_percent: None,
                        charging: Some(chg),
                        voltage_mv: None,
                        device_addr: None,
                        detected_model: None,
                        raw_battery: Some(RawFrame::from_slice(&frame)),
                        raw_online: None,
                    });
                }
            }
            Err(_) => break,
        }
    }
    // Silent/idle mouse -> immediately yield offline so caller preserves smoothed cache without blocking!
    Ok(BatteryInfo::offline(None, None, None))
}

fn read_vt3se_battery(
    input_coll: &HidCollection,
    all_colls: &[HidCollection],
) -> Result<BatteryInfo, ProtocolError> {
    let sibling = input_coll.physical_sibling_key();
    let trigger = all_colls
        .iter()
        .find(|c| {
            c.vid == input_coll.vid
                && c.pid == input_coll.pid
                && c.usage_page == 0xFF02
                && c.usage == 0x0001
                && c.feature_len >= 9
                && c.physical_sibling_key() == sibling
        })
        .or_else(|| {
            all_colls.iter().find(|c| {
                c.vid == input_coll.vid
                    && c.pid == input_coll.pid
                    && c.usage_page == 0xFF02
                    && c.usage == 0x0001
                    && c.feature_len >= 9
            })
        });
    let Some(trigger_coll) = trigger else {
        return Ok(BatteryInfo::offline(None, None, None));
    };

    let rx = HidHandle::open_read_only(input_coll).or_else(|_| HidHandle::open_rw(input_coll))?;
    let tx = HidHandle::open_feature(trigger_coll)?;
    rx.flush();
    tx.set_feature(&VT3SE_TRIGGER)?;

    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, 350) as u32;
        match rx.read_report(rem) {
            Ok(frame) => {
                if let Some(pct) = parse_vt3se_reply(&frame) {
                    return Ok(BatteryInfo {
                        online: true,
                        percent: Some(pct),
                        voltage_percent: None,
                        charging: None,
                        voltage_mv: None,
                        device_addr: None,
                        detected_model: None,
                        raw_battery: Some(RawFrame::from_slice(&frame)),
                        raw_online: None,
                    });
                }
            }
            Err(_) => break,
        }
    }
    Ok(BatteryInfo::offline(None, None, None))
}

/// Polls one Rapoo endpoint with access to `all_colls` (for VT3SE sibling trigger & `0x2A` fallback).
pub fn poll_endpoint_devices(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    fetch_driver: bool,
) -> Vec<PolledSlot> {
    let battery = read_battery_with_siblings(coll, all_colls, spec);
    let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
        let info = read_driver_info(coll, spec).unwrap_or_default();
        let caps = write_capabilities(spec, &info);
        Some((info, caps))
    } else {
        None
    };
    vec![PolledSlot {
        device_index: 0xFF,
        canonical_key: Some(canonical_key_for_pid(spec.pid)),
        dynamic_name: None,
        battery,
        driver,
    }]
}

pub fn read_battery_with_siblings(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
) -> Result<BatteryInfo, ProtocolError> {
    if spec.pid == VT3SE_PID {
        return read_vt3se_battery(coll, all_colls);
    }
    if coll.usage_page == 0xFF00 && coll.usage == 0x000E {
        let conn = if spec.connection == ConnectionMode::Wired {
            CONN_WIRED
        } else {
            CONN_RECEIVER
        };
        if let Ok(handle) = HidHandle::open_rw(coll)
            && let Some((pct, chg, raw)) = read_config_battery(&handle, conn)
        {
            return Ok(BatteryInfo {
                online: true,
                percent: Some(pct),
                voltage_percent: None,
                charging: Some(chg),
                voltage_mv: None,
                device_addr: None,
                detected_model: None,
                raw_battery: Some(raw),
                raw_online: None,
            });
        }
        // Fallback to sibling `0xFF0B:0x0104` Feature `0x2A` (works even while idle).
        if let Some(status_coll) = all_colls.iter().find(|c| {
            c.vid == coll.vid
                && c.pid == coll.pid
                && c.usage_page == 0xFF0B
                && c.usage == 0x0104
                && c.feature_len >= 10
        }) && let Some((pct, raw)) = read_feature_2a_from_coll(status_coll)
        {
            return Ok(BatteryInfo {
                online: true,
                percent: Some(pct),
                voltage_percent: None,
                charging: (spec.connection == ConnectionMode::Wired).then_some(true),
                voltage_mv: None,
                device_addr: None,
                detected_model: None,
                raw_battery: Some(raw),
                raw_online: None,
            });
        }
        return Ok(BatteryInfo::offline(None, None, None));
    }
    if coll.usage_page == 0xFF0B && coll.usage == 0x0104 {
        return match read_feature_2a_from_coll(coll) {
            Some((pct, raw)) => Ok(BatteryInfo {
                online: true,
                percent: Some(pct),
                voltage_percent: None,
                charging: (spec.connection == ConnectionMode::Wired).then_some(true),
                voltage_mv: None,
                device_addr: None,
                detected_model: None,
                raw_battery: Some(raw),
                raw_online: None,
            }),
            None => Ok(BatteryInfo::offline(None, None, None)),
        };
    }
    listen_passive_nonblocking(coll, spec.pid)
}

pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    read_battery_with_siblings(coll, &[], spec)
}

/// Walks Rapoo `0xBA` EEPROM registers when available (`0xFF00:0x000E`), stopping early if asleep.
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let mut info = DriverInfo::default();
    if coll.usage_page != 0xFF00 || coll.usage != 0x000E {
        return Ok(info);
    }
    let Ok(handle) = HidHandle::open_rw(coll) else {
        return Ok(info);
    };
    let conn = if spec.connection == ConnectionMode::Wired {
        CONN_WIRED
    } else {
        CONN_RECEIVER
    };

    let mut consecutive_misses = 0u8;

    if let Some(blk) = read_config_block(&handle, conn, ADDR_PERFORMANCE, 4) {
        consecutive_misses = 0;
        let code = if spec.connection == ConnectionMode::Wired {
            blk[2]
        } else {
            blk[0]
        };
        info.polling_rate_hz = decode_polling_rate(code);
    } else {
        consecutive_misses += 1;
    }

    if let Some(blk) = read_config_block(&handle, conn, ADDR_SENSOR, 4) {
        consecutive_misses = 0;
        info.motion_sync = Some(blk[1] == 1);
    } else {
        consecutive_misses += 1;
        if consecutive_misses >= 2 {
            return Ok(info);
        }
    }

    if let Some(blk) = read_config_block(&handle, conn, ADDR_DPI_X, 16) {
        let count = usize::from(blk[14]).saturating_add(1).min(7);
        let mut stages = Vec::with_capacity(count);
        for i in 0..count {
            stages.push(u32::from(u16::from_le_bytes([blk[i * 2], blk[i * 2 + 1]])));
        }
        info.dpi_stages = Some(stages);
    } else {
        consecutive_misses += 1;
        if consecutive_misses >= 2 {
            return Ok(info);
        }
    }

    if let Some(blk) = read_config_block(&handle, conn, ADDR_ACTIVE_STAGE, 4) {
        let idx = usize::from(blk[0]);
        if idx < 7 {
            info.active_dpi_stage = Some((idx + 1) as u8);
            if let Some(ref stages) = info.dpi_stages
                && let Some(&dpi) = stages.get(idx)
            {
                info.active_dpi = Some(dpi);
            }
        }
    }

    if let Some(blk) = read_config_block(&handle, conn, ADDR_TIMING, 4) {
        if let Some(&ms) = DEBOUNCE_TABLE_MS.get(usize::from(blk[0])) {
            info.debounce_ms = Some(ms);
        }
        if blk[2] > 0 {
            info.sleep_secs = Some(u16::from(blk[2]).saturating_mul(60));
        }
        let flags = blk[3];
        info.angle_snapping = Some((flags & FLAG_ANGLE_SNAP_OFF) == 0);
        info.ripple_control = Some((flags & FLAG_RIPPLE_OFF) == 0);
    }

    Ok(info)
}

/// All Rapoo branches stay strictly read-only (`ReadOnlySubmodel`) in this release.
pub fn write_capabilities(_spec: &DeviceSpec, _info: &DriverInfo) -> WriteCaps {
    WriteCaps {
        readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
        ..WriteCaps::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_sleeping_zero_and_placeholders_across_all_branches() {
        // Branch B: BB B0 7-byte push
        assert_eq!(
            parse_passive_bbb0(&[0xBB, 0xB0, 0x42, 0x40, 0x06, 0x01, 85]),
            Some((85, false))
        );
        assert_eq!(
            parse_passive_bbb0(&[0xBB, 0xB0, 0x42, 0x40, 0x06, 0x02, 96]),
            Some((96, true))
        );
        // Sleeping / empty 0% rejected
        assert_eq!(
            parse_passive_bbb0(&[0xBB, 0xB0, 0x42, 0x40, 0x06, 0x01, 0]),
            None
        );

        // Branch C: VT7 rejects 0 and 1 placeholder
        let mut vt7 = [0u8; 19];
        vt7[0] = 0x07;
        vt7[1] = 0x20;
        vt7[7] = 0x02;
        vt7[8] = 1;
        assert_eq!(parse_passive_07(&vt7, 0x1413), None);
        vt7[8] = 64;
        assert_eq!(parse_passive_07(&vt7, 0x1413), Some((64, true)));

        // Branch C: VT3 Max Gen2 verifies mouse PID 0x4617 & rejects 0%
        let vt3 = [
            0x07, 0x20, 0x00, 0x20, 0x03, 0x20, 0x03, 0x00, 76, 0x00, 0x03, 0x01, 0x01, 0x17, 0x46,
            0x00, 0x00, 0x01, 0xB8,
        ];
        assert_eq!(parse_passive_07(&vt3, 0x1417), Some((76, false)));
        let mut vt3_zero = vt3;
        vt3_zero[8] = 0;
        assert_eq!(parse_passive_07(&vt3_zero, 0x1417), None);

        // Branch C: Nordic Gen2/V2
        let mut v2 = [0u8; 19];
        v2[0] = 0x07;
        v2[1] = 0x21;
        v2[7] = 1;
        v2[8] = 84;
        assert_eq!(parse_passive_07(&v2, 0x14A5), Some((84, false)));
        v2[8] = 0;
        assert_eq!(parse_passive_07(&v2, 0x14A5), None);

        // Branch D: VT3SE
        assert_eq!(
            parse_vt3se_reply(&[0x06, 0x56, 72, 0, 0, 0, 0, 0]),
            Some(72)
        );
        assert_eq!(parse_vt3se_reply(&[0x06, 0x56, 0, 0, 0, 0, 0, 0]), None);

        // Branch A: 0xBA battery & Feature 0x2A
        assert_eq!(
            parse_config_battery(&[0xBA, 0x01, 0x01, 90, 0]),
            Some((90, false))
        );
        assert_eq!(
            parse_config_battery(&[0xBA, 0x01, 0x02, 95, 0]),
            Some((95, true))
        );
        assert_eq!(parse_config_battery(&[0xBA, 0x01, 0x01, 0, 0]), None);
        assert_eq!(
            parse_feature_2a_battery(&[0x2A, 0x01, 0x00, 0x00, 0x04, 0x11, 0x20, 0x00, 0x00, 98]),
            Some(98)
        );
        assert_eq!(
            parse_feature_2a_battery(&[0x2A, 0x01, 0x00, 0x00, 0x04, 0x11, 0x20, 0x00, 0x00, 0]),
            None
        );

        // Unified cache key
        assert_eq!(canonical_key_for_pid(0x4405), canonical_key_for_pid(0x1205));
        assert_eq!(canonical_key_for_pid(0x4613), canonical_key_for_pid(0x1413));
    }
}
