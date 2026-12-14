//! Finalmouse native HID protocol (`VID 0x361D`, `UsagePage 0xFF00`).
//!
//! Covers:
//! - **UltralightX (ULX)**: 2.4G receiver `0x0100` (also carries wired charging telemetry when paired)
//!   and direct USB `0x0102`. Uses Output Report `0x04` / Input Report `0x05` (64/65B).
//!   - Battery is reported in millivolts (`cmd 5`) and mapped through the official xpanel discharge
//!     curve into BatteryHub's smoothing state machine.
//!   - Verified writes (with read-back verification): DPI (`cmd 16`, 50..=26000, 1-DPI step),
//!     Polling Rate (`cmd 17`, `[500, 1000, 2000, 4000, 8000]`), Motion Sync (`cmd 18`),
//!     and Lift-Off Distance (`cmd 21`, `1.0 / 2.0 mm`).
//! - **Starlight X (SLX)**: 2.4G receivers `0x0300`/`0x0301` and direct USB `0x0310`/`0x0311`.
//!   Uses Output Report `0x01` / Input Report `0x02`. Strictly read-only (`ReadOnlySubmodel`)
//!   in this release pending physical hardware write verification.

use std::thread;
use std::time::{Duration, Instant};

use crate::battery_state::interpolate_voltage_percent;
use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PlannedWrite, ProtocolError, RawFrame, ReadOnlyNotice, WriteCaps,
    WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::{DeviceSpec, VID_FINALMOUSE};

pub const PID_ULX_DONGLE: u16 = 0x0100;
pub const PID_ULX_WIRED: u16 = 0x0102;
pub const PID_SLX_DONGLE_A: u16 = 0x0300;
pub const PID_SLX_DONGLE_B: u16 = 0x0301;
pub const PID_SLX_WIRED_A: u16 = 0x0310;
pub const PID_SLX_WIRED_B: u16 = 0x0311;

const REPORT_ULX_OUT: u8 = 0x04;
const REPORT_ULX_IN: u8 = 0x05;
const REPORT_DONGLE_OUT: u8 = 0x02;
const REPORT_DONGLE_IN: u8 = 0x03;
const REPORT_SLX_OUT: u8 = 0x01;
const REPORT_SLX_IN: u8 = 0x02;

const CMD_DONGLE_INFO: u8 = 10;
const CMD_DPI: u8 = 16;
const CMD_POLLING_RATE: u8 = 17;
const CMD_MOTION_SYNC: u8 = 18;
const CMD_LOD: u8 = 21;
const CMD_PAW_LOD: u8 = 25;
const CMD_PROFILE: u8 = 57;
const CMD_WAKE_ALL: u8 = 96;

pub const ULX_DPI_MIN: u32 = 50;
pub const ULX_DPI_MAX: u32 = 26_000;
pub const ULX_POLLING_RATES: [u16; 5] = [500, 1000, 2000, 4000, 8000];

/// Official xpanel ULX Li-Po discharge curve (monotonic descending mV -> %).
const ULX_MV_CURVE: [u16; 7] = [4380, 4170, 3880, 3740, 3660, 3620, 3000];
const ULX_PCT_CURVE: [u8; 7] = [100, 75, 50, 25, 10, 5, 0];

/// Returns `true` if `pid` belongs to the Starlight X family.
pub const fn is_slx_pid(pid: u16) -> bool {
    matches!(
        pid,
        PID_SLX_DONGLE_A | PID_SLX_DONGLE_B | PID_SLX_WIRED_A | PID_SLX_WIRED_B
    )
}

/// Canonical cache key unifying ULX / SLX receiver & wired USB charging PIDs.
pub fn canonical_key_for_pid(pid: u16) -> String {
    if is_slx_pid(pid) {
        format!("{VID_FINALMOUSE:04x}_slx")
    } else {
        format!("{VID_FINALMOUSE:04x}_ulx")
    }
}

/// Converts Finalmouse cell voltage in millivolts to percentage via the xpanel discharge curve.
pub fn voltage_mv_to_percent(voltage_mv: u16) -> u8 {
    if voltage_mv == 0 {
        return 0;
    }
    interpolate_voltage_percent(voltage_mv, &ULX_MV_CURVE, &ULX_PCT_CURVE)
}

/// Aligns a ULX DPI request to its hardware 1-DPI `[50, 26000]` bounds.
pub fn align_dpi(dpi: u32) -> u32 {
    dpi.clamp(ULX_DPI_MIN, ULX_DPI_MAX)
}

/// Steps ULX DPI by signed delta (`±1`, `±10`, etc.) clamped to `[50, 26000]`.
pub fn step_dpi_by(current: u32, delta: i32) -> u32 {
    let base = i64::from(align_dpi(current));
    (base + i64::from(delta)).clamp(i64::from(ULX_DPI_MIN), i64::from(ULX_DPI_MAX)) as u32
}

/// Matches Finalmouse vendor HID collections, adapting transparently to 64-byte or 65-byte reports.
pub fn collection_matches(coll: &HidCollection, spec: &DeviceSpec) -> bool {
    if coll.usage_page != 0xFF00 || coll.input_len < 4 || coll.output_len < 4 {
        return false;
    }
    if spec.pid == PID_ULX_DONGLE {
        coll.usage == 0x0001
    } else {
        true
    }
}

const fn tx_report_id(pid: u16) -> u8 {
    if is_slx_pid(pid) {
        REPORT_SLX_OUT
    } else {
        REPORT_ULX_OUT
    }
}

const fn rx_report_id(pid: u16) -> u8 {
    if is_slx_pid(pid) {
        REPORT_SLX_IN
    } else {
        REPORT_ULX_IN
    }
}

/// Builds a 64-byte Finalmouse output report (`[report_id, 2 + payload.len(), 0x80 | cmd, payload.len(), payload...]`).
/// `HidHandle::write_report` automatically pads or slices to the collection's exact `output_len` (64 or 65B).
pub fn build_command_frame(report_id: u8, cmd: u8, payload: &[u8]) -> [u8; 64] {
    let mut frame = [0u8; 64];
    let plen = payload.len().min(60);
    frame[0] = report_id;
    frame[1] = (2 + plen) as u8;
    frame[2] = 0x80 | (cmd & 0x7F);
    frame[3] = plen as u8;
    frame[4..4 + plen].copy_from_slice(&payload[..plen]);
    frame
}

/// Parsed single telemetry item from one Finalmouse input frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TelemetrySnapshot {
    pub dpi: Option<u32>,
    pub polling_rate_hz: Option<u16>,
    pub battery_mv: Option<u16>,
    pub battery_soc: Option<u8>,
    pub charging: Option<bool>,
    pub link_online: Option<bool>,
    pub motion_sync: Option<bool>,
    pub lod_mm: Option<f32>,
    pub mouse_fw: Option<String>,
    pub dongle_fw: Option<String>,
    pub raw_battery: Option<RawFrame>,
    pub raw_online: Option<RawFrame>,
}

fn decode_paw_lod_mm(raw: u8) -> Option<f32> {
    match raw {
        1 => Some(0.7),
        2 => Some(1.0),
        3 => Some(2.0),
        7..=17 => Some(f32::from(raw) / 10.0),
        _ => None,
    }
}

fn decode_ascii_trimmed(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let s: String = bytes[..end]
        .iter()
        .filter(|&&b| (0x20..=0x7E).contains(&b))
        .map(|&b| b as char)
        .collect();
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Parses one raw Finalmouse HID input report (leading Report ID byte included) into `snap`.
/// Returns `true` if the frame carried a recognized Finalmouse telemetry packet.
pub fn parse_input_frame(frame: &[u8], expected_rx_id: u8, snap: &mut TelemetrySnapshot) -> bool {
    if frame.len() < 4 {
        return false;
    }
    let rid = frame[0];
    let is_mouse_in = rid == expected_rx_id || rid == REPORT_ULX_IN || rid == REPORT_SLX_IN;
    let is_dongle_in = rid == REPORT_DONGLE_IN;
    if !is_mouse_in && !is_dongle_in {
        return false;
    }
    let inner_len = usize::from(frame[1]).min(frame.len().saturating_sub(2));
    if inner_len < 2 {
        return false;
    }
    let body = &frame[2..2 + inner_len];
    let cmd = body[0];
    let plen = usize::from(body[1]).min(body.len().saturating_sub(2));
    let payload = &body[2..2 + plen];

    if is_dongle_in {
        if cmd == CMD_DONGLE_INFO
            && plen > 1
            && let Some(fw) = decode_ascii_trimmed(&payload[..plen - 1])
        {
            snap.dongle_fw = Some(fw);
            return true;
        }
        return false;
    }

    match cmd {
        // ULX reports DPI/Polling under 3/4; SLX uses 16/17.
        3 | CMD_DPI if payload.len() >= 2 => {
            let v = u32::from(u16::from_le_bytes([payload[0], payload[1]]));
            if v >= ULX_DPI_MIN {
                snap.dpi = Some(v);
            }
            true
        }
        4 | CMD_POLLING_RATE if payload.len() >= 2 => {
            let hz = u16::from_le_bytes([payload[0], payload[1]]);
            if hz >= 125 {
                snap.polling_rate_hz = Some(hz);
            }
            true
        }
        5 if payload.len() >= 2 => {
            let mv = u16::from_le_bytes([payload[0], payload[1]]);
            if (2500..=5000).contains(&mv) {
                snap.battery_mv = Some(mv);
                snap.raw_battery = Some(RawFrame::from_slice(frame));
            }
            true
        }
        11 if plen > 1 => {
            if let Some(fw) = decode_ascii_trimmed(&payload[..plen - 1]) {
                snap.dongle_fw = Some(fw);
            }
            true
        }
        12 if plen > 1 => {
            if let Some(fw) = decode_ascii_trimmed(&payload[..plen - 1]) {
                snap.mouse_fw = Some(fw);
            }
            true
        }
        CMD_MOTION_SYNC if !payload.is_empty() => {
            snap.motion_sync = Some(payload[0] == 1);
            true
        }
        CMD_LOD if !payload.is_empty() => {
            if matches!(payload[0], 1 | 2) {
                snap.lod_mm = Some(f32::from(payload[0]));
            }
            true
        }
        CMD_PAW_LOD if !payload.is_empty() => {
            if let Some(mm) = decode_paw_lod_mm(payload[0]) {
                snap.lod_mm = Some(mm);
            }
            true
        }
        36 if !payload.is_empty() => {
            snap.link_online = Some(payload[0] != 0);
            snap.raw_online = Some(RawFrame::from_slice(frame));
            true
        }
        37 if !payload.is_empty() => {
            snap.charging = Some(payload[0] == 1);
            true
        }
        38 if payload.len() >= 3 => {
            let soc = payload[0];
            let mv = u16::from_le_bytes([payload[1], payload[2]]);
            if soc <= 100 {
                snap.battery_soc = Some(soc);
            }
            if (2500..=5000).contains(&mv) {
                snap.battery_mv = Some(mv);
            }
            snap.raw_battery = Some(RawFrame::from_slice(frame));
            true
        }
        _ => false,
    }
}

fn query_telemetry(
    handle: &HidHandle,
    pid: u16,
    full_driver: bool,
) -> Result<TelemetrySnapshot, ProtocolError> {
    let tx_rid = tx_report_id(pid);
    let rx_rid = rx_report_id(pid);
    let slx = is_slx_pid(pid);

    handle.flush();
    // Initial query primes the status burst (same sequence as xpanel / OpenMouse).
    let primer_cmd = if slx { CMD_PROFILE } else { CMD_LOD };
    let _ = handle.write_report(&build_command_frame(tx_rid, primer_cmd, &[]), 300);
    if slx && full_driver {
        let _ = handle.write_report(&build_command_frame(tx_rid, CMD_PAW_LOD, &[]), 300);
    }
    handle.write_report(&build_command_frame(tx_rid, CMD_WAKE_ALL, &[]), 300)?;
    if full_driver && !matches!(pid, PID_ULX_WIRED | PID_SLX_WIRED_A | PID_SLX_WIRED_B) {
        let dongle_rid = if slx { tx_rid } else { REPORT_DONGLE_OUT };
        let _ = handle.write_report(&build_command_frame(dongle_rid, CMD_DONGLE_INFO, &[]), 300);
    }

    let mut snap = TelemetrySnapshot::default();
    let deadline = Instant::now() + Duration::from_millis(if full_driver { 600 } else { 420 });
    let mut got_first_reply: Option<Instant> = None;

    while Instant::now() < deadline {
        let mut wait_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(120) as u32;
        if let Some(first_at) = got_first_reply {
            // Once burst starts arriving, drain for ~120 ms (full) or ~90 ms (battery) to collect trailing frames.
            let burst_tail = Duration::from_millis(if full_driver { 140 } else { 90 });
            let elapsed = first_at.elapsed();
            if elapsed >= burst_tail
                && (snap.battery_mv.is_some()
                    || snap.battery_soc.is_some()
                    || snap.link_online == Some(false))
            {
                break;
            }
            wait_ms = wait_ms.min(burst_tail.saturating_sub(elapsed).as_millis().max(10) as u32);
        }
        match handle.read_report(wait_ms.max(10)) {
            Ok(frame) => {
                if parse_input_frame(&frame, rx_rid, &mut snap) && got_first_reply.is_none() {
                    got_first_reply = Some(Instant::now());
                }
            }
            Err(_) => {
                if got_first_reply.is_some() {
                    break;
                }
            }
        }
    }

    Ok(snap)
}

/// Converts a `TelemetrySnapshot` into `BatteryInfo` (preserving offline/sleeping guard).
pub fn snapshot_to_battery(snap: &TelemetrySnapshot) -> BatteryInfo {
    if snap.link_online == Some(false) {
        return BatteryInfo::offline(None, snap.raw_online, snap.raw_battery);
    }
    let voltage_pct = snap.battery_mv.map(voltage_mv_to_percent);
    let percent = snap.battery_soc.or(voltage_pct);
    let Some(pct) = percent else {
        return BatteryInfo::offline(None, snap.raw_online, snap.raw_battery);
    };
    // Guard against bogus 0% while unplugged/sleeping.
    if pct == 0 && snap.charging != Some(true) && snap.battery_mv.is_none() {
        return BatteryInfo::offline(None, snap.raw_online, snap.raw_battery);
    }
    BatteryInfo {
        online: true,
        percent: Some(pct),
        voltage_percent: voltage_pct,
        charging: snap.charging,
        voltage_mv: snap.battery_mv,
        device_addr: None,
        detected_model: None,
        raw_battery: snap.raw_battery,
        raw_online: snap.raw_online,
    }
}

/// Converts a `TelemetrySnapshot` into `DriverInfo`.
pub fn snapshot_to_driver(snap: &TelemetrySnapshot, pid: u16) -> DriverInfo {
    DriverInfo {
        detected_model: Some(if is_slx_pid(pid) {
            "Finalmouse Starlight X"
        } else {
            "Finalmouse UltralightX"
        }),
        active_dpi: snap.dpi,
        active_dpi_stage: snap.dpi.map(|_| 1),
        dpi_stages: snap.dpi.map(|d| vec![d]),
        polling_rate_hz: snap.polling_rate_hz,
        lod_mm: snap.lod_mm,
        motion_sync: if is_slx_pid(pid) {
            None
        } else {
            snap.motion_sync
        },
        mouse_firmware: snap.mouse_fw.clone(),
        dongle_firmware: snap.dongle_fw.clone(),
        ..DriverInfo::default()
    }
}

/// Minimal battery query (does not wake sleeping mouse if link reports offline).
pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    let handle = HidHandle::open_rw(coll)?;
    let snap = query_telemetry(&handle, spec.pid, false)?;
    Ok(snapshot_to_battery(&snap))
}

/// Full telemetry read (DPI, polling rate, LOD, MotionSync, firmware).
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let handle = HidHandle::open_rw(coll)?;
    let snap = query_telemetry(&handle, spec.pid, true)?;
    Ok(snapshot_to_driver(&snap, spec.pid))
}

/// Hardware-verified write capabilities: ULX verified writable, Starlight X read-only.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if is_slx_pid(spec.pid) {
        return WriteCaps {
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    WriteCaps {
        writable: true,
        can_edit_dpi: true,
        dpi_min: ULX_DPI_MIN,
        dpi_max: ULX_DPI_MAX,
        dpi_button_step: 10,
        dpi_fine_step: Some(1),
        polling_rates: ULX_POLLING_RATES.to_vec(),
        lod_tenths_mm: vec![10, 20],
        sleep_secs: Vec::new(),
        debounce_presets_ms: Vec::new(),
        debounce_max_ms: 0,
        can_motion_sync: info.motion_sync.is_some(),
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

/// Plans exact Finalmouse ULX write frames for `--set-dry-run` and live writes.
pub fn plan_write(
    spec: &DeviceSpec,
    _info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if is_slx_pid(spec.pid) {
        return Err(ProtocolError::Unsupported(
            "Finalmouse Starlight X is read-only in this release",
        ));
    }
    let tx_rid = tx_report_id(spec.pid);
    match param {
        WriteParam::DpiStageValue { dpi, .. } => {
            let aligned = align_dpi(dpi) as u16;
            let frame = build_command_frame(tx_rid, CMD_DPI, &aligned.to_le_bytes());
            Ok(PlannedWrite {
                summary: format!("Finalmouse ULX set DPI -> {aligned}"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            // Strictly enforce firmware-supported ULX polling rate ladder before sending.
            if !ULX_POLLING_RATES.contains(&hz) {
                return Err(ProtocolError::InvalidParam(
                    "Finalmouse ULX polling rate must be 500/1000/2000/4000/8000 Hz",
                ));
            }
            let frame = build_command_frame(tx_rid, CMD_POLLING_RATE, &hz.to_le_bytes());
            Ok(PlannedWrite {
                summary: format!("Finalmouse ULX set polling rate -> {hz} Hz"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: true,
            })
        }
        WriteParam::MotionSync(enabled) => {
            let frame = build_command_frame(tx_rid, CMD_MOTION_SYNC, &[u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!(
                    "Finalmouse ULX set Motion Sync -> {}",
                    if enabled { "ON" } else { "OFF" }
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            let mm = match tenths {
                10 => 1u8,
                20 => 2u8,
                _ => {
                    return Err(ProtocolError::InvalidParam(
                        "Finalmouse ULX LOD supports 1.0 mm or 2.0 mm only",
                    ));
                }
            };
            let frame = build_command_frame(tx_rid, CMD_LOD, &[mm]);
            Ok(PlannedWrite {
                summary: format!("Finalmouse ULX set LOD -> {mm}.0 mm"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        _ => Err(ProtocolError::Unsupported(
            "parameter not supported by Finalmouse ULX protocol",
        )),
    }
}

fn readback_matches(param: WriteParam, info: &DriverInfo) -> bool {
    match param {
        WriteParam::DpiStageValue { dpi, .. } => info.active_dpi == Some(align_dpi(dpi)),
        WriteParam::PollingRateHz(hz) => info.polling_rate_hz == Some(hz),
        WriteParam::MotionSync(on) => info.motion_sync == Some(on),
        WriteParam::LodTenthsMm(tenths) => info
            .lod_mm
            .is_some_and(|mm| (mm * 10.0).round() as u8 == tenths),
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
    let handle = HidHandle::open_rw(coll)?;
    // Pre-write online check
    let pre = query_telemetry(&handle, spec.pid, false)?;
    if pre.link_online == Some(false) {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "Finalmouse is offline or asleep",
        });
    }

    let mut steps = Vec::with_capacity(planned.frames.len());
    for tx in &planned.frames {
        handle.write_report(tx.as_slice(), 400)?;
        steps.push(WriteTraceStep {
            tx: *tx,
            rx_frames: Vec::new(),
            ack_matched: true,
            attempts: 1,
        });
    }
    thread::sleep(Duration::from_millis(if planned.needs_reconnect_delay {
        220
    } else {
        80
    }));

    let snap = query_telemetry(&handle, spec.pid, true)?;
    let readback = snapshot_to_driver(&snap, spec.pid);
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
            detail: "Finalmouse readback unavailable",
        });
    };
    if !trace.readback_matched {
        return Err(ProtocolError::WriteFailed {
            stage: "mismatch",
            detail: "Finalmouse hardware readback mismatch",
        });
    }
    Ok(readback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ConnectionMode, ProtocolKind, SensorKind};

    fn ulx_spec(pid: u16) -> DeviceSpec {
        DeviceSpec {
            vid: VID_FINALMOUSE,
            pid,
            default_name: "Finalmouse UltralightX",
            brand: Brand::Finalmouse,
            connection: if pid == PID_ULX_WIRED {
                ConnectionMode::Wired
            } else {
                ConnectionMode::Wireless
            },
            protocol: ProtocolKind::Finalmouse,
            default_sensor: SensorKind::Native,
        }
    }

    #[test]
    fn voltage_curve_and_0x0100_telemetry_decode() {
        assert_eq!(voltage_mv_to_percent(4380), 100);
        assert_eq!(voltage_mv_to_percent(4170), 75);
        assert_eq!(voltage_mv_to_percent(3880), 50);
        assert_eq!(voltage_mv_to_percent(3740), 25);
        assert_eq!(voltage_mv_to_percent(3620), 5);
        assert_eq!(voltage_mv_to_percent(3000), 0);
        assert_eq!(voltage_mv_to_percent(0), 0);

        // Unified wired/wireless canonical key
        assert_eq!(
            canonical_key_for_pid(PID_ULX_DONGLE),
            canonical_key_for_pid(PID_ULX_WIRED)
        );
        assert_eq!(
            canonical_key_for_pid(PID_SLX_DONGLE_A),
            canonical_key_for_pid(PID_SLX_WIRED_A)
        );

        // Mock ULX 0x05 burst on 0x0100 receiver (charging over USB cable)
        let mut snap = TelemetrySnapshot::default();
        // cmd 5: 3880 mV (0x0F28)
        let f_bat = [REPORT_ULX_IN, 4, 5, 2, 0x28, 0x0F];
        assert!(parse_input_frame(&f_bat, REPORT_ULX_IN, &mut snap));
        // cmd 37: charging = 1
        let f_chg = [REPORT_ULX_IN, 3, 37, 1, 1];
        assert!(parse_input_frame(&f_chg, REPORT_ULX_IN, &mut snap));
        // cmd 36: link = 1
        let f_link = [REPORT_ULX_IN, 3, 36, 1, 1];
        assert!(parse_input_frame(&f_link, REPORT_ULX_IN, &mut snap));
        // cmd 3: DPI 1600, cmd 4: 4000 Hz, cmd 18: MotionSync ON, cmd 21: 1 mm
        assert!(parse_input_frame(
            &[REPORT_ULX_IN, 4, 3, 2, 0x40, 0x06],
            REPORT_ULX_IN,
            &mut snap
        ));
        assert!(parse_input_frame(
            &[REPORT_ULX_IN, 4, 4, 2, 0xA0, 0x0F],
            REPORT_ULX_IN,
            &mut snap
        ));
        assert!(parse_input_frame(
            &[REPORT_ULX_IN, 3, 18, 1, 1],
            REPORT_ULX_IN,
            &mut snap
        ));
        assert!(parse_input_frame(
            &[REPORT_ULX_IN, 3, 21, 1, 1],
            REPORT_ULX_IN,
            &mut snap
        ));

        let bat = snapshot_to_battery(&snap);
        assert!(bat.online);
        assert_eq!(bat.percent, Some(50));
        assert_eq!(bat.voltage_mv, Some(3880));
        assert_eq!(bat.charging, Some(true));

        let drv = snapshot_to_driver(&snap, PID_ULX_DONGLE);
        assert_eq!(drv.active_dpi, Some(1600));
        assert_eq!(drv.polling_rate_hz, Some(4000));
        assert_eq!(drv.motion_sync, Some(true));
        assert_eq!(drv.lod_mm, Some(1.0));

        // Link down -> sleeping offline
        let mut sleep_snap = snap.clone();
        assert!(parse_input_frame(
            &[REPORT_ULX_IN, 3, 36, 1, 0],
            REPORT_ULX_IN,
            &mut sleep_snap
        ));
        assert!(!snapshot_to_battery(&sleep_snap).online);
    }

    #[test]
    fn ulx_write_planning_and_slx_readonly_guard() {
        let ulx = ulx_spec(PID_ULX_DONGLE);
        let info = DriverInfo::default();
        let plan_dpi = plan_write(
            &ulx,
            &info,
            WriteParam::DpiStageValue { stage: 1, dpi: 800 },
        )
        .expect("ULX DPI plan");
        assert_eq!(
            &plan_dpi.frames[0].as_slice()[..6],
            &[0x04, 4, 0x80 | 16, 2, 0x20, 0x03]
        );
        // Reject unsupported 125 Hz polling rate before sending
        assert!(plan_write(&ulx, &info, WriteParam::PollingRateHz(125)).is_err());
        let plan_hz =
            plan_write(&ulx, &info, WriteParam::PollingRateHz(2000)).expect("ULX 2000 Hz plan");
        assert_eq!(
            &plan_hz.frames[0].as_slice()[..6],
            &[0x04, 4, 0x80 | 17, 2, 0xD0, 0x07]
        );

        // Starlight X must remain strictly read-only
        let slx = ulx_spec(PID_SLX_DONGLE_A);
        let caps = write_capabilities(&slx, &info);
        assert!(!caps.writable);
        assert_eq!(caps.readonly_notice, Some(ReadOnlyNotice::ReadOnlySubmodel));
        assert!(
            plan_write(
                &slx,
                &info,
                WriteParam::DpiStageValue { stage: 1, dpi: 800 }
            )
            .is_err()
        );
    }
}
