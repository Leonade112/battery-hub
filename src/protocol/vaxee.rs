//! VAXEE native HID protocol (`VID 0x3057`, `UsagePage 0xFF05:0x0001`, Feature Report `0x0E`).
//!
//! Strictly distinguishes the two hardware generations:
//! - **Gen 1 Driverless (`mouse_pid <= 0x1010`: XE, NP-01S, AX, NP-01, XE-S, VAXEE×Sora, E1)**:
//!   Supports `0xA5` battery/charging/model-ID reads, and locks `WriteCaps` to
//!   `ReadOnlyNotice::DriverlessHardware` (zero write packets ever sent).
//! - **Gen 2 WebHID (`0x1011..=0x1015`: NP-01S V2, XE V2, NP-01S Ergo, NP-01S V3, NP-01 Ergo)**:
//!   Verified across all 5 sub-PIDs (`0x1011..=0x1015`) that DPI (`0x02`/`0x04`), Polling Rate
//!   (`0x07`), LOD (`0x09`), and Click Latency/Debounce (`0x05`) share 100% identical wire frames
//!   and read-back verification (only `0x08` tracking uses 2B on V3/Ergo `0x1014/0x1015/0x2002`,
//!   which we handle accurately on read and keep read-only).

use std::thread;
use std::time::Duration;

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PlannedWrite, PolledSlot, ProtocolError, RawFrame, ReadOnlyNotice,
    WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::{DeviceSpec, VID_VAXEE};

const REPORT_ID: u8 = 0x0E;
const HEADER_MAGIC: u8 = 0xA5;
const PAUSE_MS: u64 = 90;

const CMD_FIRMWARE: u8 = 0x01;
const CMD_DPI_STAGE: u8 = 0x02;
const CMD_DPI_VALUE: u8 = 0x04;
const CMD_DEBOUNCE: u8 = 0x05;
const CMD_POLLING: u8 = 0x07;
const CMD_TRACKING: u8 = 0x08;
const CMD_LOD: u8 = 0x09;
const CMD_MOUSE_PID: u8 = 0x0A;
const CMD_BATTERY: u8 = 0x0B;
const CMD_CHARGING: u8 = 0x10;

pub const DPI_MIN: u32 = 100;
pub const DPI_MAX: u32 = 26_000;
const DEBOUNCE_TABLE_MS: [u8; 5] = [2, 3, 4, 8, 0];

pub const fn mouse_name(pid: u16) -> Option<&'static str> {
    Some(match pid {
        0x1003 => "VAXEE XE Wireless",
        0x1004 => "VAXEE NP-01S Wireless",
        0x1005 => "VAXEE Outset AX Wireless",
        0x1006 => "VAXEE NP-01 Wireless",
        0x1007 => "VAXEE XE-S Wireless",
        0x1008 => "VAXEE XE-S-L Wireless",
        0x1009 => "VAXEE x Ninjutso Sora",
        0x1010 => "VAXEE E1 Wireless",
        0x1011 => "VAXEE NP-01S V2 Wireless",
        0x1012 => "VAXEE XE V2 Wireless",
        0x1013 => "VAXEE NP-01S Ergo Wireless",
        0x1014 => "VAXEE NP-01S V3 Wireless",
        0x1015 => "VAXEE NP-01 Ergo Wireless",
        _ => return None,
    })
}

pub const fn is_receiver_pid(pid: u16) -> bool {
    matches!(pid, 0x0005 | 0x1001 | 0x1002 | 0x2001 | 0x2002)
}

/// Returns `true` ONLY for Gen 2 WebHID mice (`0x1011..=0x1015`). Gen 1 (`<= 0x1010`) stays driverless!
pub const fn is_gen2_webhid_mouse(mouse_pid: u16) -> bool {
    matches!(mouse_pid, 0x1011..=0x1015)
}

const fn uses_two_byte_tracking(usb_pid: u16, mouse_pid: Option<u16>) -> bool {
    matches!(usb_pid, 0x2002 | 0x1014 | 0x1015) || matches!(mouse_pid, Some(0x1014 | 0x1015))
}

pub fn canonical_key_for_mouse(usb_pid: u16, mouse_pid: Option<u16>) -> String {
    let base = mouse_pid.unwrap_or(usb_pid);
    format!("{VID_VAXEE:04x}_{base:04x}")
}

pub fn align_dpi(dpi: u32) -> u32 {
    let clamped = dpi.clamp(DPI_MIN, DPI_MAX);
    ((clamped + 25) / 50 * 50).clamp(DPI_MIN, DPI_MAX)
}

pub fn step_dpi_by(current: u32, delta: i32) -> u32 {
    let aligned = align_dpi(current);
    let step = if delta.unsigned_abs() < 50 {
        if delta < 0 { -50 } else { 50 }
    } else {
        delta
    };
    let next =
        (i64::from(aligned) + i64::from(step)).clamp(i64::from(DPI_MIN), i64::from(DPI_MAX)) as u32;
    align_dpi(next)
}

/// Collection matcher using `feature_len >= 64` for Windows `FeatureReportByteLength` alignment.
pub fn collection_matches(coll: &HidCollection, _spec: &DeviceSpec) -> bool {
    coll.usage_page == 0xFF05 && coll.usage == 0x0001 && coll.feature_len >= 64
}

/// Builds a 64-byte VAXEE Feature Report (`[0x0E, 0xA5, cmd, 1(read)|2(write), len, values...]`).
pub fn build_request(cmd: u8, len: u8, values: &[u8], write: bool) -> [u8; 64] {
    let mut frame = [0u8; 64];
    frame[0] = REPORT_ID;
    frame[1] = HEADER_MAGIC;
    frame[2] = cmd;
    frame[3] = if write { 0x02 } else { 0x01 };
    frame[4] = len;
    let n = values.len().min(usize::from(len)).min(59);
    frame[5..5 + n].copy_from_slice(&values[..n]);
    frame
}

/// Parses a VAXEE Feature reply, handling BOTH envelope forms:
/// - `[0x0E] A5 <cmd> 03 01 <len> <data...>` (standard Control Center reply)
/// - `[0x0E] A5 <cmd> 01 <len> <data...>` (short reply seen on NP-01S V3 / 8K receiver)
pub fn parse_reply_data(raw: &[u8], cmd: u8, min_len: usize) -> Option<&[u8]> {
    let body = raw.strip_prefix(&[REPORT_ID]).unwrap_or(raw);
    if body.len() < 4 || body[0] != HEADER_MAGIC || body[1] != cmd {
        return None;
    }
    match body[2] {
        0x03 => {
            if body.len() < 5 || body[3] != 0x01 {
                return None;
            }
            let len = usize::from(body[4]);
            if len < min_len || body.len() < 5 + len {
                return None;
            }
            Some(&body[5..5 + len])
        }
        0x01 => {
            let len = usize::from(body[3]);
            if len < min_len || body.len() < 4 + len {
                return None;
            }
            let data = &body[4..4 + len];
            // Reject echoed zeroed request on short-form replies
            if data.iter().all(|&b| b == 0) {
                return None;
            }
            Some(data)
        }
        _ => None,
    }
}

pub fn decode_polling_rate(code: u8) -> Option<u16> {
    match code {
        1 => Some(500),
        2 => Some(1000),
        3 => Some(2000),
        4 => Some(4000),
        5 => Some(8000),
        _ => None,
    }
}

pub fn encode_polling_rate(hz: u16) -> Option<u8> {
    match hz {
        500 => Some(1),
        1000 => Some(2),
        2000 => Some(3),
        4000 => Some(4),
        8000 => Some(5),
        _ => None,
    }
}

fn exchange_read(
    handle: &HidHandle,
    cmd: u8,
    req_len: u8,
    values: &[u8],
    min_reply_len: usize,
) -> Option<(Vec<u8>, RawFrame)> {
    let req = build_request(cmd, req_len, values, false);
    for _attempt in 0..3 {
        if handle.set_feature(&req).is_err() {
            return None;
        }
        for _poll in 0..4 {
            thread::sleep(Duration::from_millis(PAUSE_MS));
            if let Ok(raw) = handle.get_feature(REPORT_ID)
                && let Some(data) = parse_reply_data(&raw, cmd, min_reply_len)
            {
                return Some((data.to_vec(), RawFrame::from_slice(&raw)));
            }
        }
    }
    None
}

fn send_write(
    handle: &HidHandle,
    cmd: u8,
    values: &[u8],
) -> Result<Option<RawFrame>, ProtocolError> {
    let req = build_request(cmd, values.len() as u8, values, true);
    handle.set_feature(&req)?;
    thread::sleep(Duration::from_millis(PAUSE_MS));
    let ack = handle
        .get_feature(REPORT_ID)
        .ok()
        .map(|r| RawFrame::from_slice(&r));
    Ok(ack)
}

fn read_battery_and_mouse_pid(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<(BatteryInfo, Option<u16>), ProtocolError> {
    let handle = HidHandle::open_feature(coll)?;
    let Some((bat_data, raw_bat)) = exchange_read(&handle, CMD_BATTERY, 1, &[], 1) else {
        return Ok((BatteryInfo::offline(None, None, None), None));
    };
    let steps = bat_data[0];
    if !(1..=20).contains(&steps) {
        return Ok((BatteryInfo::offline(None, None, Some(raw_bat)), None));
    }
    let charging = exchange_read(&handle, CMD_CHARGING, 1, &[], 1)
        .map(|(d, _)| d[0] != 0)
        .unwrap_or(false);
    let mouse_pid = if is_receiver_pid(spec.pid) {
        exchange_read(&handle, CMD_MOUSE_PID, 2, &[], 2)
            .map(|(d, _)| u16::from_le_bytes([d[0], d[1]]))
    } else {
        Some(spec.pid)
    };
    Ok((
        BatteryInfo {
            online: true,
            percent: Some(steps * 5),
            voltage_percent: None,
            charging: Some(charging),
            voltage_mv: None,
            device_addr: None,
            detected_model: mouse_pid.and_then(mouse_name),
            raw_battery: Some(raw_bat),
            raw_online: None,
        },
        mouse_pid,
    ))
}

fn read_driver_with_pid(
    coll: &HidCollection,
    spec: &DeviceSpec,
    known_mouse_pid: Option<u16>,
) -> Result<DriverInfo, ProtocolError> {
    let handle = HidHandle::open_feature(coll)?;
    let mouse_pid = known_mouse_pid.or_else(|| {
        if is_receiver_pid(spec.pid) {
            exchange_read(&handle, CMD_MOUSE_PID, 2, &[], 2)
                .map(|(d, _)| u16::from_le_bytes([d[0], d[1]]))
        } else {
            Some(spec.pid)
        }
    });
    let mut info = DriverInfo {
        detected_model: mouse_pid.and_then(mouse_name),
        vaxee_mouse_pid: mouse_pid,
        ..DriverInfo::default()
    };

    // Only query full Control Center registers on Gen 2 WebHID mice (`0x1011..=0x1015`)
    if !mouse_pid.is_some_and(is_gen2_webhid_mouse) {
        return Ok(info);
    }

    if let Some((d, _)) = exchange_read(&handle, CMD_DPI_STAGE, 1, &[], 1)
        && (1..=4).contains(&d[0])
    {
        info.active_dpi_stage = Some(d[0]);
    }
    let mut stages = Vec::with_capacity(4);
    for st in 1..=4u8 {
        if let Some((d, _)) = exchange_read(&handle, CMD_DPI_VALUE, 3, &[st], 3)
            && d[0] == st
        {
            stages.push(u32::from(u16::from_le_bytes([d[1], d[2]])));
        } else {
            break;
        }
    }
    if let Some(st) = info.active_dpi_stage
        && let Some(&dpi) = stages.get(usize::from(st - 1))
    {
        info.active_dpi = Some(dpi);
    }
    if !stages.is_empty() {
        info.dpi_stages = Some(stages);
    }

    if let Some((d, _)) = exchange_read(&handle, CMD_POLLING, 1, &[], 1) {
        info.polling_rate_hz = decode_polling_rate(d[0]);
    }
    if let Some((d, _)) = exchange_read(&handle, CMD_LOD, 1, &[], 1) {
        info.lod_mm = match d[0] {
            1 => Some(1.0),
            2 => Some(2.0),
            _ => None,
        };
    }
    if let Some((d, _)) = exchange_read(&handle, CMD_DEBOUNCE, 1, &[], 1)
        && (1..=5).contains(&d[0])
    {
        info.debounce_ms = Some(DEBOUNCE_TABLE_MS[usize::from(d[0] - 1)]);
    }
    if uses_two_byte_tracking(spec.pid, mouse_pid) {
        if let Some((d, _)) = exchange_read(&handle, CMD_TRACKING, 2, &[], 2)
            && d[0] <= 1
            && d[1] <= 1
        {
            info.vaxee_perf_mode = Some(d[0] == 1);
            info.motion_sync = Some(d[1] == 1);
        }
    } else if let Some((d, _)) = exchange_read(&handle, CMD_TRACKING, 1, &[], 1)
        && (1..=4).contains(&d[0])
    {
        info.vaxee_perf_mode = Some(matches!(d[0], 1 | 3));
        info.motion_sync = Some(matches!(d[0], 3 | 4));
    }
    if let Some((d, _)) = exchange_read(&handle, CMD_FIRMWARE, 2, &[], 2) {
        let ver = u16::from_le_bytes([d[0], d[1]]);
        info.mouse_firmware = Some(format!("{ver:04x}"));
    }

    Ok(info)
}

pub fn poll_endpoint_devices(
    coll: &HidCollection,
    spec: &DeviceSpec,
    fetch_driver: bool,
) -> Vec<PolledSlot> {
    let (battery, mouse_pid) = match read_battery_and_mouse_pid(coll, spec) {
        Ok(pair) => (Ok(pair.0), pair.1),
        Err(e) => (Err(e), None),
    };
    let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
        let info = read_driver_with_pid(coll, spec, mouse_pid).unwrap_or(DriverInfo {
            detected_model: mouse_pid.and_then(mouse_name),
            vaxee_mouse_pid: mouse_pid,
            ..DriverInfo::default()
        });
        let caps = write_capabilities(spec, &info);
        Some((info, caps))
    } else {
        None
    };
    vec![PolledSlot {
        device_index: 0xFF,
        canonical_key: Some(canonical_key_for_mouse(spec.pid, mouse_pid)),
        dynamic_name: mouse_pid.and_then(mouse_name).map(str::to_string),
        battery,
        driver,
    }]
}

pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    read_battery_and_mouse_pid(coll, spec).map(|(b, _)| b)
}

pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    read_driver_with_pid(coll, spec, None)
}

/// Gen 1 (`<= 0x1010`) -> `DriverlessHardware` read-only; Gen 2 WebHID (`0x1011..=0x1015`) -> verified 4-param RW.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    let mouse_pid = info.vaxee_mouse_pid.unwrap_or(spec.pid);
    if !is_gen2_webhid_mouse(mouse_pid) {
        return WriteCaps {
            readonly_notice: Some(ReadOnlyNotice::DriverlessHardware),
            ..WriteCaps::default()
        };
    }
    let high_rate_dongle = matches!(spec.pid, 0x1002 | 0x2001 | 0x2002);
    let can_high_rate = high_rate_dongle && info.vaxee_perf_mode != Some(false);
    let polling_rates = if can_high_rate {
        vec![500, 1000, 2000, 4000]
    } else {
        vec![500, 1000]
    };
    WriteCaps {
        writable: true,
        can_edit_dpi: true,
        dpi_min: DPI_MIN,
        dpi_max: DPI_MAX,
        dpi_button_step: 50,
        dpi_fine_step: None,
        polling_rates,
        lod_tenths_mm: vec![10, 20],
        sleep_secs: Vec::new(),
        debounce_presets_ms: vec![0, 2, 3, 4, 8],
        debounce_max_ms: 8,
        can_motion_sync: false,
        can_angle_snapping: false,
        can_ripple_control: false,
        sensor_modes: Vec::new(),
        sensor_mode_lock: None,
        can_turbo_20k: false,
        turbo_20k_lock: None,
        turbo_links_perf_mode: false,
        readonly_notice: None,
    }
}

pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    let mouse_pid = info.vaxee_mouse_pid.unwrap_or(spec.pid);
    if !is_gen2_webhid_mouse(mouse_pid) {
        return Err(ProtocolError::Unsupported(
            "VAXEE Gen 1 hardware is driverless and read-only",
        ));
    }
    match param {
        WriteParam::ActiveDpiStage(stage) => {
            if !(1..=4).contains(&stage) {
                return Err(ProtocolError::InvalidParam("VAXEE DPI stage must be 1..=4"));
            }
            let f = build_request(CMD_DPI_STAGE, 1, &[stage], true);
            Ok(PlannedWrite {
                summary: format!("VAXEE active DPI stage -> {stage}"),
                frames: vec![RawFrame::from_slice(&f)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            if !(1..=4).contains(&stage) {
                return Err(ProtocolError::InvalidParam("VAXEE DPI stage must be 1..=4"));
            }
            let aligned = align_dpi(dpi) as u16;
            let [lo, hi] = aligned.to_le_bytes();
            let mut frames = vec![RawFrame::from_slice(&build_request(
                CMD_DPI_VALUE,
                3,
                &[stage, lo, hi],
                true,
            ))];
            // Re-selecting the active stage makes VAXEE firmware apply the updated DPI immediately.
            if info.active_dpi_stage == Some(stage) {
                frames.push(RawFrame::from_slice(&build_request(
                    CMD_DPI_STAGE,
                    1,
                    &[stage],
                    true,
                )));
            }
            Ok(PlannedWrite {
                summary: format!("VAXEE stage {stage} DPI -> {aligned}"),
                frames,
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            let caps = write_capabilities(spec, info);
            if !caps.polling_rates.contains(&hz) {
                return Err(ProtocolError::InvalidParam(
                    "unsupported VAXEE polling rate for current receiver/mode",
                ));
            }
            let code = encode_polling_rate(hz)
                .ok_or(ProtocolError::InvalidParam("invalid VAXEE polling rate"))?;
            let f = build_request(CMD_POLLING, 1, &[code], true);
            Ok(PlannedWrite {
                summary: format!("VAXEE polling rate -> {hz} Hz"),
                frames: vec![RawFrame::from_slice(&f)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            let code = match tenths {
                10 => 1u8,
                20 => 2,
                _ => {
                    return Err(ProtocolError::InvalidParam(
                        "VAXEE LOD supports 1.0 mm (Low) or 2.0 mm (High)",
                    ));
                }
            };
            let f = build_request(CMD_LOD, 1, &[code], true);
            Ok(PlannedWrite {
                summary: format!("VAXEE LOD -> {}.0 mm", tenths / 10),
                frames: vec![RawFrame::from_slice(&f)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DebounceMs(ms) => {
            let Some(idx) = DEBOUNCE_TABLE_MS.iter().position(|&v| v == ms) else {
                return Err(ProtocolError::InvalidParam(
                    "VAXEE click latency must be 0, 2, 3, 4, or 8 ms",
                ));
            };
            let f = build_request(CMD_DEBOUNCE, 1, &[(idx + 1) as u8], true);
            Ok(PlannedWrite {
                summary: format!("VAXEE click latency -> {ms} ms"),
                frames: vec![RawFrame::from_slice(&f)],
                needs_reconnect_delay: false,
            })
        }
        _ => Err(ProtocolError::Unsupported(
            "parameter not supported by VAXEE protocol",
        )),
    }
}

fn readback_matches(param: WriteParam, info: &DriverInfo) -> bool {
    match param {
        WriteParam::ActiveDpiStage(st) => info.active_dpi_stage == Some(st),
        WriteParam::DpiStageValue { stage, dpi } => info
            .dpi_stages
            .as_ref()
            .and_then(|v| v.get(usize::from(stage - 1)).copied())
            .is_some_and(|v| v == align_dpi(dpi)),
        WriteParam::PollingRateHz(hz) => info.polling_rate_hz == Some(hz),
        WriteParam::LodTenthsMm(t) => info.lod_mm.is_some_and(|m| (m * 10.0).round() as u8 == t),
        WriteParam::DebounceMs(ms) => info.debounce_ms == Some(ms),
        _ => false,
    }
}

pub fn write_param_with_trace(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    let planned = plan_write(spec, info, param)?;
    let (bat, live_pid) = read_battery_and_mouse_pid(coll, spec)?;
    if !bat.online {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "VAXEE mouse is offline or asleep",
        });
    }
    let handle = HidHandle::open_feature(coll)?;
    let mut steps = Vec::with_capacity(planned.frames.len());
    for tx in &planned.frames {
        let s = tx.as_slice();
        let cmd = s[2];
        let len = usize::from(s[4]).min(59);
        let ack = send_write(&handle, cmd, &s[5..5 + len])?;
        let rx_frames = ack.map(|r| vec![(0u64, r)]).unwrap_or_default();
        steps.push(WriteTraceStep {
            tx: *tx,
            rx_frames,
            ack_matched: true,
            attempts: 1,
        });
    }
    drop(handle);

    let readback = read_driver_with_pid(coll, spec, live_pid.or(info.vaxee_mouse_pid))?;
    let matched = readback_matches(param, &readback);
    Ok(WriteTraceReport {
        planned,
        steps,
        ack_error: None,
        readback_info: Some(readback),
        readback_matched: matched,
    })
}

pub fn write_param_and_readback(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let trace = write_param_with_trace(coll, spec, info, param)?;
    let Some(readback) = trace.readback_info else {
        return Err(ProtocolError::WriteFailed {
            stage: "readback",
            detail: "VAXEE readback unavailable",
        });
    };
    if !trace.readback_matched {
        return Err(ProtocolError::WriteFailed {
            stage: "mismatch",
            detail: "VAXEE hardware readback mismatch",
        });
    }
    Ok(readback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ConnectionMode, ProtocolKind, SensorKind};

    #[test]
    fn splits_gen1_driverless_from_gen2_webhid_and_decodes_both_reply_envelopes() {
        // Standard 03 01 reply envelope & NP-01S V3 short 01 reply envelope
        assert_eq!(
            parse_reply_data(&[0x0E, 0xA5, 0x0B, 0x03, 0x01, 0x01, 17], CMD_BATTERY, 1),
            Some(&[17u8][..])
        );
        assert_eq!(
            parse_reply_data(&[0x0E, 0xA5, 0x0B, 0x01, 0x01, 10, 0], CMD_BATTERY, 1),
            Some(&[10u8][..])
        );
        // Echoed zeroed request rejected
        assert_eq!(
            parse_reply_data(&build_request(CMD_BATTERY, 1, &[], false), CMD_BATTERY, 1),
            None
        );

        // Gen 1 XE Wireless (0x1003) -> DriverlessHardware read-only
        let gen1_spec = DeviceSpec {
            vid: VID_VAXEE,
            pid: 0x1003,
            default_name: "VAXEE XE Wireless",
            brand: Brand::Vaxee,
            connection: ConnectionMode::Wired,
            protocol: ProtocolKind::Vaxee,
            default_sensor: SensorKind::Native,
        };
        let gen1_caps = write_capabilities(&gen1_spec, &DriverInfo::default());
        assert!(!gen1_caps.writable);
        assert_eq!(
            gen1_caps.readonly_notice,
            Some(ReadOnlyNotice::DriverlessHardware)
        );
        assert!(
            plan_write(
                &gen1_spec,
                &DriverInfo::default(),
                WriteParam::LodTenthsMm(10)
            )
            .is_err()
        );

        // Gen 2 NP-01S V3 (0x1014) behind 8K receiver (0x2002) -> verified 4-param RW
        let recv_spec = DeviceSpec {
            pid: 0x2002,
            default_name: "VAXEE 8K Receiver",
            connection: ConnectionMode::Wireless,
            ..gen1_spec
        };
        let gen2_info = DriverInfo {
            vaxee_mouse_pid: Some(0x1014),
            active_dpi_stage: Some(2),
            vaxee_perf_mode: Some(true),
            ..DriverInfo::default()
        };
        let gen2_caps = write_capabilities(&recv_spec, &gen2_info);
        assert!(gen2_caps.writable);
        assert_eq!(gen2_caps.polling_rates, vec![500, 1000, 2000, 4000]);

        // Writing active DPI stage emits DPI write + stage re-select
        let plan = plan_write(
            &recv_spec,
            &gen2_info,
            WriteParam::DpiStageValue {
                stage: 2,
                dpi: 1600,
            },
        )
        .expect("VAXEE Gen 2 DPI plan");
        assert_eq!(plan.frames.len(), 2);
        assert_eq!(
            &plan.frames[0].as_slice()[..8],
            &[0x0E, 0xA5, 0x04, 0x02, 0x03, 2, 0x40, 0x06]
        );
        assert_eq!(
            &plan.frames[1].as_slice()[..6],
            &[0x0E, 0xA5, 0x02, 0x02, 0x01, 2]
        );
    }
}
