//! Scyrox S-Center 2.0 64-byte Report 0x08 protocol (`VID 0x395A`, `FF00:0002`).
//!
//! Verified against `zzy6-a/ScyroxTray` (`ScyroxV2.cs`, `Probe10.cs`) and `mousedock` (`ScyroxV12Dpi.cs`):
//! - Report ID: `0x08`, 64-byte Input & Output reports.
//! - Checksum: `buf[63] = sum(buf[0..63]) & 0xFF` (additive low byte at index 63).
//! - Error flag: `rx[62] == 0` for valid replies (`1` = error or request echo).
//! - Lightweight status (`0x2E 0x00 0x03`):
//!   `rx[4]` = battery % (0..100), `rx[5]` = charging (1/0), `rx[6]` = connected (1/0),
//!   `rx[12..14]` = paired VID LE, `rx[14..16]` = paired PID LE (`0x000B`=V6s, `0x000D`=V8s).
//! - Firmware version (`0x18` / `0x21`): `rx[4].rx[5]`.
//! - Profile stream (`0x01`): streams active/inactive profiles until `rx[1] == 0x01 && rx[3] == 0`;
//!   active profile (`rx[4] == rx[5]`) provides DPI stages (`rx[8..18]`, 5×u16 LE),
//!   split-axis overrides (`0x25` flags + `0x23` values), polling rate index (`rx[18]`, `0..=6`),
//!   LOD (`rx[23]`, `0..=10` => `0.7..=1.7 mm`), debounce (`rx[25]`, ms),
//!   sleep timeout (`rx[27..31]`, u32 LE ms), MotionSync (`rx[31]`),
//!   angle snapping (`0x28`), and optional ripple control (`0x3C`).

use std::thread;
use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidHandle, enumerate_hid};
use crate::protocol::{
    BatteryInfo, DriverInfo, PerfRawDiag, PlannedWrite, ProtocolError, RawFrame, SensorMode,
    WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep, collection_matches,
};
use crate::registry::{Brand, ConnectionMode, DeviceSpec, lookup_scyrox_v2_paired};

const REPORT_ID: u8 = 0x08;
const FRAME_LEN: usize = 64;

const CMD_READ_PROFILES: u8 = 0x01;
const CMD_SET_DPI: u8 = 0x0A;
const CMD_SET_POLLING_RATE: u8 = 0x0C;
const CMD_SET_LOD: u8 = 0x11;
const CMD_SET_PERFORMANCE: u8 = 0x12;
const CMD_SET_DEBOUNCE: u8 = 0x13;
const CMD_SET_SLEEP: u8 = 0x15;
const CMD_SET_MOTION_SYNC: u8 = 0x16;
const CMD_VERSION_PRIMARY: u8 = 0x18;
const CMD_VERSION_ALT: u8 = 0x21;
const CMD_AXIS_VALUES: u8 = 0x23;
const CMD_AXIS_FLAGS: u8 = 0x25;
const CMD_SAMPLE_20K: u8 = 0x27;
const CMD_ANGLE_SNAP: u8 = 0x28;
const CMD_DEVICE_STATUS: u8 = 0x2E;
const CMD_RIPPLE_CONTROL: u8 = 0x3C;

pub const DPI_MIN: u32 = 100;
pub const DPI_MAX: u32 = 50_000;
const DEFAULT_SLOTS_DPI: [u16; 6] = [400, 800, 1600, 3200, 6400, 12800];

/// Returns `true` for officially verified `VID 0x395A` S-Center 2.0 PIDs (`products.js`).
pub const fn is_verified_scyrox64_pid(brand: Brand, pid: u16) -> bool {
    matches!(brand, Brand::Scyrox) && matches!(pid, 0x0003..=0x0012)
}

/// Clamps `dpi` to S-Center 2.0 native 1-DPI hardware bounds (`100..=50000`).
pub fn align_dpi(dpi: u32) -> u32 {
    dpi.clamp(DPI_MIN, DPI_MAX)
}

/// Steps `current` DPI by signed `delta` (`-10`, `-1`, `+1`, `+10`) within `100..=50000`.
pub fn step_dpi_by(current: u32, delta: i32) -> u32 {
    let cur = align_dpi(current);
    if delta == 0 {
        return cur;
    }
    let mag = delta.unsigned_abs();
    if delta > 0 {
        cur.saturating_add(mag).min(DPI_MAX)
    } else {
        cur.saturating_sub(mag).max(DPI_MIN)
    }
}

/// Builds a 64-byte S-Center 2.0 output report with explicit `(cmd, len, data)` and additive
/// checksum at byte 63 (matches `gaming.scyrox.net/protocol.js` `packet(type, len, data, 0)`).
pub fn build_frame(cmd: u8, len: u8, data: &[u8]) -> [u8; FRAME_LEN] {
    let mut buf = [0u8; FRAME_LEN];
    buf[0] = REPORT_ID;
    buf[1] = cmd;
    buf[2] = 0x00;
    buf[3] = len;
    let copy_len = data.len().min(FRAME_LEN - 5);
    buf[4..4 + copy_len].copy_from_slice(&data[..copy_len]);
    let sum = buf[..FRAME_LEN - 1]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    buf[FRAME_LEN - 1] = sum;
    buf
}

/// Builds a 64-byte S-Center 2.0 output report from a raw command slice (for read queries).
pub fn build_packet(command: &[u8]) -> [u8; FRAME_LEN] {
    let mut buf = [0u8; FRAME_LEN];
    buf[0] = REPORT_ID;
    let copy_len = command.len().min(FRAME_LEN - 2);
    buf[1..1 + copy_len].copy_from_slice(&command[..copy_len]);
    let sum = buf[..FRAME_LEN - 1]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    buf[FRAME_LEN - 1] = sum;
    buf
}

/// Encodes polling rate in Hz to S-Center 2.0 single-byte rate index (`0..=6`).
pub fn encode_polling_rate(hz: u16) -> Option<u8> {
    match hz {
        125 => Some(0),
        250 => Some(1),
        500 => Some(2),
        1000 => Some(3),
        2000 => Some(4),
        4000 => Some(5),
        8000 => Some(6),
        _ => None,
    }
}

/// Validates a 64-byte S-Center 2.0 reply frame (`report_id == 0x08`, `error == 0`, checksum OK).
pub fn is_valid_reply(frame: &[u8]) -> bool {
    if frame.len() < FRAME_LEN || frame[0] != REPORT_ID || frame[62] != 0 {
        return false;
    }
    let sum = frame[..FRAME_LEN - 1]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    sum == frame[FRAME_LEN - 1]
}

/// Parsed fields of a `0x2E` device-status frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusReply {
    pub battery: u8,
    pub charging: bool,
    pub connected: bool,
    pub paired_vid: u16,
    pub paired_pid: u16,
}

/// Parses a validated `0x2E` status response.
pub fn parse_status(frame: &[u8]) -> Option<StatusReply> {
    if !is_valid_reply(frame) || frame[1] != CMD_DEVICE_STATUS {
        return None;
    }
    if frame[4] > 100 || frame[5] > 1 || frame[6] > 1 {
        return None;
    }
    let paired_vid = u16::from_le_bytes([frame[12], frame[13]]);
    let paired_pid = u16::from_le_bytes([frame[14], frame[15]]);
    Some(StatusReply {
        battery: frame[4],
        charging: frame[5] == 1,
        connected: frame[6] == 1,
        paired_vid,
        paired_pid,
    })
}

/// Parses battery percentage from a `0x01` active-profile frame (fallback for Scyrox V12M `0006`).
pub fn parse_profile_battery(frame: &[u8]) -> Option<u8> {
    if !is_valid_reply(frame) || frame[1] != CMD_READ_PROFILES || frame[3] == 0 {
        return None;
    }
    let active = frame[4];
    let profile = frame[5];
    let dpi_count = frame[7];
    if active > 3 || profile != active || !(1..=5).contains(&dpi_count) || frame[20] > 100 {
        return None;
    }
    Some(frame[20])
}

/// Decodes S-Center 2.0 `config[24]` performance mode (`0=Standard`, `1=Competitive`, `2=Extreme`).
pub const fn decode_performance_mode(code: u8) -> Option<SensorMode> {
    match code {
        0 => Some(SensorMode::Standard),
        1 => Some(SensorMode::Competitive),
        2 => Some(SensorMode::Extreme),
        _ => None,
    }
}

/// Decoded fields of a Scyrox S-Center 2.0 (`0x01`) active profile frame.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedProfile {
    pub active_profile: u8,
    pub active_dpi_stage: u8,
    pub dpi_stages: Vec<u32>,
    pub polling_rate_hz: Option<u16>,
    pub lod_mm: Option<f32>,
    pub debounce_ms: Option<u8>,
    pub sleep_secs: Option<u16>,
    pub motion_sync: Option<bool>,
    pub sensor_mode: Option<SensorMode>,
    pub raw_performance_byte: u8,
}

/// Decodes S-Center 2.0 single-byte polling rate index (`0..=6`) or legacy u16 Hz.
pub fn decode_polling_rate(b18: u8, b19: u8) -> Option<u16> {
    if b19 == 0 {
        match b18 {
            0 => return Some(125),
            1 => return Some(250),
            2 => return Some(500),
            3 => return Some(1000),
            4 => return Some(2000),
            5 => return Some(4000),
            6 => return Some(8000),
            _ => {}
        }
    }
    let raw_hz = u16::from_le_bytes([b18, b19]);
    match raw_hz {
        125 | 250 | 500 | 1000 | 2000 | 4000 | 8000 => Some(raw_hz),
        _ => None,
    }
}

/// Decodes a validated S-Center 2.0 `0x01` active profile frame (plus optional split-axis frames).
/// Verified against `gaming.scyrox.net/protocol.js` (`accept()`):
/// `b[18]=rate_idx(0..6)`, `b[23]=lod(0..10 => 0.7..1.7mm)`, `b[25]=debounce(0..30ms)`,
/// `b[27..31]=sleep_ms(u32 LE)`, `b[31]=motion_sync(0|1)`.
pub fn parse_profile_info(
    config: &[u8],
    axis_flags: Option<&[u8]>,
    axis_values: Option<&[u8]>,
) -> Option<ParsedProfile> {
    if config.len() < FRAME_LEN || config[3] < 2 {
        return None;
    }
    let active_profile = config[4] + 1;
    let active_idx = config[6];
    let count = config[7];
    if !(1..=6).contains(&count) || active_idx >= count {
        return None;
    }

    let mut stages = Vec::with_capacity(usize::from(count));
    for i in 0..usize::from(count) {
        let mut dpi = if i == 5 {
            u16::from_le_bytes([config[39], config[40]])
        } else {
            u16::from_le_bytes([config[8 + i * 2], config[9 + i * 2]])
        };
        if let Some(flags) = axis_flags
            && flags.len() >= 4 + usize::from(count)
            && flags[4 + i] == 1
            && let Some(axes) = axis_values
        {
            let off = 5 + i * 4;
            if axes.len() >= off + 2 {
                dpi = u16::from_le_bytes([axes[off], axes[off + 1]]);
            }
        }
        if !(50..=50_000).contains(&dpi) {
            return None;
        }
        stages.push(u32::from(dpi));
    }

    let polling_rate_hz = decode_polling_rate(config[18], config[19]);
    let lod_mm = (config[23] <= 10).then(|| (7.0 + f32::from(config[23])) / 10.0);
    let raw_performance_byte = config[24];
    let sensor_mode = decode_performance_mode(raw_performance_byte);
    let debounce_ms = (config[25] <= 30).then_some(config[25]);
    let sleep_ms = u32::from_le_bytes([config[27], config[28], config[29], config[30]]);
    let sleep_secs = (1_000..=86_400_000)
        .contains(&sleep_ms)
        .then(|| (sleep_ms / 1_000).min(u32::from(u16::MAX)) as u16);
    let motion_sync = (config[31] <= 1).then_some(config[31] == 1);

    Some(ParsedProfile {
        active_profile,
        active_dpi_stage: active_idx + 1,
        dpi_stages: stages,
        polling_rate_hz,
        lod_mm,
        debounce_ms,
        sleep_secs,
        motion_sync,
        sensor_mode,
        raw_performance_byte,
    })
}

fn query_status(dev: &HidHandle) -> Result<(StatusReply, RawFrame), ProtocolError> {
    let req = build_packet(&[CMD_DEVICE_STATUS, 0x00, 0x03]);
    let res = dev.transact(&req, 650, |frame| {
        parse_status(frame).map(|st| (st, RawFrame::from_slice(&frame[..FRAME_LEN])))
    })?;
    Ok(res)
}

fn query_version(dev: &HidHandle, cmd: u8) -> Option<String> {
    let req = build_packet(&[cmd]);
    dev.transact(&req, 350, |frame| {
        if is_valid_reply(frame) && frame[1] == cmd && (frame[4] != 0 || frame[5] != 0) {
            Some(format!("v{}.{:02}", frame[4], frame[5]))
        } else {
            None
        }
    })
    .ok()
}

/// Lightweight battery + charging query ONLY: sends a single `0x2E 0x00 0x03` 64-byte packet.
/// Opens and immediately closes its own Win32 HID handle.
pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;

    // V12M (`395A:0006`) exposes battery inside its `0x01` active profile frame.
    if spec.pid == 0x0006 {
        let req = build_packet(&[CMD_READ_PROFILES]);
        let (pct, raw) = dev.transact(&req, 1500, |frame| {
            parse_profile_battery(frame).map(|p| (p, RawFrame::from_slice(&frame[..FRAME_LEN])))
        })?;
        dev.flush();
        return Ok(BatteryInfo {
            online: true,
            percent: Some(pct),
            voltage_percent: None,
            charging: None,
            voltage_mv: None,
            device_addr: None,
            detected_model: None,
            raw_battery: Some(raw),
            raw_online: None,
        });
    }

    let (status, raw) = query_status(&dev)?;
    let paired_model = lookup_scyrox_v2_paired(status.paired_vid, status.paired_pid);
    if !status.connected {
        // Disconnected / sleeping mouse reports 0% in 0x2E — treat as offline, never fake 0%.
        let mut offline = BatteryInfo::offline(None, None, Some(raw));
        offline.detected_model = paired_model;
        return Ok(offline);
    }

    Ok(BatteryInfo {
        online: true,
        percent: Some(status.battery),
        voltage_percent: None,
        charging: Some(status.charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: paired_model,
        raw_battery: Some(raw),
        raw_online: None,
    })
}

/// Live profile DPI/XY snapshot captured before modifying DPI so untouched stages and
/// independent X/Y flags (`0x25` / `0x23`) are strictly preserved.
#[derive(Clone, Debug)]
struct ProfileSnapshot {
    dpi_slots: usize,
    level: u8,
    count: u8,
    dpi_all: Vec<u16>,
    x: Vec<u16>,
    y: Vec<u16>,
    xy: Vec<bool>,
    parsed: ParsedProfile,
    angle_snapping: Option<bool>,
    turbo_20k: Option<bool>,
    turbo_raw: Option<[u8; 4]>,
}

impl ProfileSnapshot {
    fn from_frames(
        config: &[u8],
        axis_flags: Option<&[u8]>,
        axis_values: Option<&[u8]>,
        angle_snapping: Option<bool>,
        turbo_20k: Option<bool>,
        turbo_raw: Option<[u8; 4]>,
    ) -> Option<Self> {
        let parsed = parse_profile_info(config, axis_flags, axis_values)?;
        let count = config[7];
        let level = config[6];
        let dpi_slots = if count == 6 { 6 } else { 5 };
        let mut dpi_all = Vec::with_capacity(dpi_slots);
        for i in 0..dpi_slots {
            let raw = if i == 5 {
                u16::from_le_bytes([config[39], config[40]])
            } else {
                u16::from_le_bytes([config[8 + i * 2], config[9 + i * 2]])
            };
            let v = if (100..=50_000).contains(&raw) {
                raw
            } else {
                DEFAULT_SLOTS_DPI[i]
            };
            dpi_all.push(v);
        }
        let mut xy = vec![false; dpi_slots];
        if let Some(flags) = axis_flags {
            for (i, slot) in xy.iter_mut().enumerate() {
                if flags.len() > 4 + i {
                    *slot = flags[4 + i] == 1;
                }
            }
        }
        let mut x = dpi_all.clone();
        let mut y = dpi_all.clone();
        if let Some(axes) = axis_values {
            let axis_n = usize::from(axes[3]).min(dpi_slots);
            for i in 0..axis_n {
                let off = 5 + i * 4;
                if axes.len() >= off + 4 {
                    let xv = u16::from_le_bytes([axes[off], axes[off + 1]]);
                    let yv = u16::from_le_bytes([axes[off + 2], axes[off + 3]]);
                    if (100..=50_000).contains(&xv) {
                        x[i] = xv;
                    }
                    if (100..=50_000).contains(&yv) {
                        y[i] = yv;
                    }
                }
            }
        }
        Some(Self {
            dpi_slots,
            level,
            count,
            dpi_all,
            x,
            y,
            xy,
            parsed,
            angle_snapping,
            turbo_20k,
            turbo_raw,
        })
    }

    fn from_driver_info(info: &DriverInfo) -> Self {
        let stages = info.dpi_stages.as_deref().unwrap_or(&[]);
        let count = (stages.len() as u8).clamp(1, 6);
        let dpi_slots = if count == 6 { 6 } else { 5 };
        let mut dpi_all = Vec::with_capacity(dpi_slots);
        for (i, &fallback_dpi) in DEFAULT_SLOTS_DPI.iter().enumerate().take(dpi_slots) {
            let v = stages
                .get(i)
                .copied()
                .map(|d| align_dpi(d) as u16)
                .unwrap_or(fallback_dpi);
            dpi_all.push(v);
        }
        let level = info
            .active_dpi_stage
            .unwrap_or(1)
            .saturating_sub(1)
            .min(count.saturating_sub(1));
        let raw_performance_byte = match info.sensor_mode {
            Some(SensorMode::Competitive) => 1,
            Some(SensorMode::Extreme) => 2,
            _ => 0,
        };
        let parsed = ParsedProfile {
            active_profile: info.active_profile.unwrap_or(1),
            active_dpi_stage: level + 1,
            dpi_stages: dpi_all[..usize::from(count)]
                .iter()
                .map(|&v| u32::from(v))
                .collect(),
            polling_rate_hz: info.polling_rate_hz,
            lod_mm: info.lod_mm,
            debounce_ms: info.debounce_ms,
            sleep_secs: info.sleep_secs,
            motion_sync: info.motion_sync,
            sensor_mode: info.sensor_mode,
            raw_performance_byte,
        };
        Self {
            dpi_slots,
            level,
            count,
            x: dpi_all.clone(),
            y: dpi_all.clone(),
            xy: vec![false; dpi_slots],
            dpi_all,
            parsed,
            angle_snapping: info.angle_snapping,
            turbo_20k: info.turbo_20k,
            turbo_raw: None,
        }
    }

    fn build_dpi_frame(&self) -> [u8; FRAME_LEN] {
        let mut data = Vec::with_capacity(2 + self.dpi_slots * 2);
        data.push(self.level);
        data.push(self.count);
        for &v in &self.dpi_all[..self.dpi_slots] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        build_frame(CMD_SET_DPI, (2 + self.dpi_slots * 2) as u8, &data)
    }

    fn build_xy_frame(&self) -> [u8; FRAME_LEN] {
        let mut data = Vec::with_capacity(1 + self.dpi_slots * 4);
        data.push(self.level);
        for i in 0..self.dpi_slots {
            data.extend_from_slice(&self.x[i].to_le_bytes());
            data.extend_from_slice(&self.y[i].to_le_bytes());
        }
        build_frame(CMD_AXIS_VALUES, self.dpi_slots as u8, &data)
    }
}

fn read_profile_snapshot(dev: &HidHandle) -> Option<ProfileSnapshot> {
    let req = build_packet(&[CMD_READ_PROFILES]);
    dev.flush();
    dev.write_report(&req, 500).ok()?;
    let deadline = Instant::now() + Duration::from_millis(1400);
    let mut active_config: Option<Vec<u8>> = None;
    let mut active_flags: Option<Vec<u8>> = None;
    let mut active_axes: Option<Vec<u8>> = None;
    let mut active_angle: Option<bool> = None;
    let mut active_sample: Option<bool> = None;
    let mut active_sample_raw: Option<[u8; 4]> = None;
    let mut reading_active_profile = false;

    while Instant::now() < deadline {
        let left_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(100) as u32;
        let Ok(frame) = dev.read_report(left_ms.max(1)) else {
            break;
        };
        if !is_valid_reply(&frame) {
            continue;
        }
        match frame[1] {
            CMD_READ_PROFILES if frame[3] == 0 => {
                // End of profile stream.
                break;
            }
            CMD_READ_PROFILES => {
                reading_active_profile = frame[4] <= 3 && frame[4] == frame[5];
                if reading_active_profile {
                    active_config = Some(frame);
                    active_flags = None;
                    active_axes = None;
                    active_angle = None;
                    active_sample = None;
                    active_sample_raw = None;
                }
            }
            CMD_AXIS_FLAGS if reading_active_profile => {
                active_flags = Some(frame);
            }
            CMD_AXIS_VALUES if reading_active_profile => {
                active_axes = Some(frame);
            }
            CMD_SAMPLE_20K if reading_active_profile && frame[4] <= 1 => {
                active_sample = Some(frame[4] == 1);
                active_sample_raw = Some([frame[1], frame[2], frame[3], frame[4]]);
            }
            CMD_ANGLE_SNAP if reading_active_profile && frame[4] <= 1 => {
                active_angle = Some(frame[4] == 1);
            }
            _ => {}
        }
    }
    dev.flush();

    let cfg = active_config.as_deref()?;
    ProfileSnapshot::from_frames(
        cfg,
        active_flags.as_deref(),
        active_axes.as_deref(),
        active_angle,
        active_sample,
        active_sample_raw,
    )
}

/// Probes optional ripple-control support (`0x3C`); returns `None` on firmware that rejects or ignores it.
fn probe_ripple_control(dev: &HidHandle) -> Option<bool> {
    let ripple_req = build_packet(&[CMD_RIPPLE_CONTROL]);
    dev.transact(&ripple_req, 250, |frame| {
        if is_valid_reply(frame) && frame[1] == CMD_RIPPLE_CONTROL && frame[3] == 1 && frame[4] <= 1
        {
            Some(frame[4] == 1)
        } else {
            None
        }
    })
    .ok()
}

/// Full driver-parameter query for Scyrox `395A`: paired model identity, firmware versions,
/// active profile, DPI stages, polling rate, LOD, debounce, sleep, MotionSync, angle snapping,
/// and probed ripple control. Unsupported fields remain `None`.
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;
    let mut info = DriverInfo::default();

    // 1. Check connection and paired mouse PID via `0x2E` (skip on V12M `0006` which lacks `0x2E`).
    if spec.pid != 0x0006
        && let Ok((status, _)) = query_status(&dev)
    {
        info.detected_model = lookup_scyrox_v2_paired(status.paired_vid, status.paired_pid);
        if !status.connected {
            return Ok(info);
        }
    }

    // 2. Query firmware versions (`0x18` and `0x21`).
    info.mouse_firmware = query_version(&dev, CMD_VERSION_PRIMARY);
    info.dongle_firmware = query_version(&dev, CMD_VERSION_ALT);

    // 3. Stream profile configuration via `0x01` until end-of-stream (`rx[1]==0x01 && rx[3]==0`).
    if let Some(snap) = read_profile_snapshot(&dev) {
        info.active_profile = Some(snap.parsed.active_profile);
        info.active_dpi_stage = Some(snap.parsed.active_dpi_stage);
        info.active_dpi = snap
            .parsed
            .dpi_stages
            .get(usize::from(snap.parsed.active_dpi_stage - 1))
            .copied();
        info.dpi_stages = Some(snap.parsed.dpi_stages);
        info.polling_rate_hz = snap.parsed.polling_rate_hz;
        info.lod_mm = snap.parsed.lod_mm;
        info.debounce_ms = snap.parsed.debounce_ms;
        info.sleep_secs = snap.parsed.sleep_secs;
        info.motion_sync = snap.parsed.motion_sync;
        info.angle_snapping = snap.angle_snapping;
        info.sensor_mode = snap.parsed.sensor_mode;
        info.turbo_20k = snap.turbo_20k;

        let mut perf_raw = PerfRawDiag::default();
        perf_raw.set_mode("0x01[24]", &[snap.parsed.raw_performance_byte]);
        if let Some(sr) = snap.turbo_raw {
            perf_raw.set_turbo("0x27", &sr);
        }
        info.perf_raw = Some(perf_raw);
    }

    // 4. Optional ripple-control probe (`0x3C`), ignored gracefully on older firmware.
    info.ripple_control = probe_ripple_control(&dev);

    Ok(info)
}

/// Computes hardware-verified writable capabilities for a `Scyrox64` (`VID 0x395A`) device.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if !is_verified_scyrox64_pid(spec.brand, spec.pid) {
        return WriteCaps::default();
    }
    WriteCaps {
        writable: true,
        can_edit_dpi: true,
        dpi_min: DPI_MIN,
        dpi_max: DPI_MAX,
        dpi_button_step: 10,
        dpi_fine_step: Some(1),
        polling_rates: vec![125, 250, 500, 1000, 2000, 4000, 8000],
        lod_tenths_mm: (7..=17).collect(),
        sleep_secs: vec![30, 60, 120, 300, 600, 1800],
        debounce_presets_ms: vec![0, 2, 4, 6, 8, 12, 15, 30],
        debounce_max_ms: 30,
        can_motion_sync: info.motion_sync.is_some(),
        can_angle_snapping: info.angle_snapping.is_some(),
        // Ripple control (`0x3C`) unlocks ONLY if the live probe confirmed firmware support.
        can_ripple_control: info.ripple_control.is_some(),
        sensor_modes: if info.sensor_mode.is_some() {
            vec![SensorMode::Standard, SensorMode::Competitive]
        } else {
            Vec::new()
        },
        sensor_mode_lock: None,
        // 20K FPS (`0x27`) unlocks ONLY when the `0x01` profile stream advertised sub-frame `0x27`.
        can_turbo_20k: info.turbo_20k.is_some(),
        turbo_20k_lock: None,
        turbo_links_perf_mode: false,
        readonly_notice: None,
    }
}

fn plan_write_with_snapshot(
    spec: &DeviceSpec,
    info: &DriverInfo,
    snap_opt: Option<&ProfileSnapshot>,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if !is_verified_scyrox64_pid(spec.brand, spec.pid) {
        return Err(ProtocolError::Unsupported(
            "Scyrox64 write disabled for unverified PID",
        ));
    }

    match param {
        WriteParam::ActiveDpiStage(stage_1based) => {
            let mut snap = snap_opt
                .cloned()
                .unwrap_or_else(|| ProfileSnapshot::from_driver_info(info));
            if stage_1based == 0 || stage_1based > snap.count {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            snap.level = stage_1based - 1;
            let mut frames = vec![RawFrame::from_slice(&snap.build_dpi_frame())];
            let has_xy = snap.xy.iter().any(|&v| v);
            if has_xy {
                frames.push(RawFrame::from_slice(&snap.build_xy_frame()));
            }
            Ok(PlannedWrite {
                summary: format!(
                    "Scyrox64 DPI stage = {stage_1based}/{} (cmd 0x0A{})",
                    snap.count,
                    if has_xy { " + 0x23 XY" } else { "" }
                ),
                frames,
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            let mut snap = snap_opt
                .cloned()
                .unwrap_or_else(|| ProfileSnapshot::from_driver_info(info));
            if stage == 0 || stage > snap.count {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let aligned = align_dpi(dpi) as u16;
            let idx = usize::from(stage - 1);
            snap.dpi_all[idx] = aligned;
            let mut frames = vec![RawFrame::from_slice(&snap.build_dpi_frame())];
            let split_axis = snap.xy.get(idx).copied().unwrap_or(false);
            if split_axis {
                snap.x[idx] = aligned;
                snap.y[idx] = aligned;
                frames.push(RawFrame::from_slice(&snap.build_xy_frame()));
            }
            Ok(PlannedWrite {
                summary: format!(
                    "Scyrox64 DPI stage {stage} = {aligned} DPI (cmd 0x0A{})",
                    if split_axis { " + 0x23 XY" } else { "" }
                ),
                frames,
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            let code = encode_polling_rate(hz)
                .ok_or(ProtocolError::InvalidParam("unsupported polling rate"))?;
            let frame = build_frame(CMD_SET_POLLING_RATE, 1, &[code]);
            Ok(PlannedWrite {
                summary: format!("Scyrox64 PollingRate = {hz} Hz (idx {code}) @ cmd 0x0C"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: true,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            if !(7..=17).contains(&tenths) {
                return Err(ProtocolError::InvalidParam(
                    "LOD out of range (0.7..=1.7 mm)",
                ));
            }
            let code = tenths - 7;
            let frame = build_frame(CMD_SET_LOD, 1, &[code]);
            Ok(PlannedWrite {
                summary: format!(
                    "Scyrox64 LOD = {:.1} mm (code {code}) @ cmd 0x11",
                    f32::from(tenths) / 10.0
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SleepSecs(secs) => {
            let ms = u32::from(secs) * 1_000;
            if !(1_000..=86_400_000).contains(&ms) {
                return Err(ProtocolError::InvalidParam("sleep timeout out of range"));
            }
            let frame = build_frame(CMD_SET_SLEEP, 4, &ms.to_le_bytes());
            Ok(PlannedWrite {
                summary: format!("Scyrox64 Sleep = {secs}s ({ms} ms) @ cmd 0x15"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DebounceMs(ms) => {
            if ms > 30 {
                return Err(ProtocolError::InvalidParam("debounce exceeds 30 ms"));
            }
            let frame = build_frame(CMD_SET_DEBOUNCE, 2, &[ms, 0]);
            Ok(PlannedWrite {
                summary: format!("Scyrox64 Debounce = {ms} ms @ cmd 0x13"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::MotionSync(enabled) => {
            let frame = build_frame(CMD_SET_MOTION_SYNC, 1, &[u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!("Scyrox64 MotionSync = {enabled} @ cmd 0x16"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::AngleSnapping(enabled) => {
            // Strictly `len = 0, data = [0|1]` per `gaming.scyrox.net/app.js` (`line: [40, 0]`).
            let frame = build_frame(CMD_ANGLE_SNAP, 0, &[u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!("Scyrox64 AngleSnapping = {enabled} (len=0) @ cmd 0x28"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::RippleControl(enabled) => {
            if info.ripple_control.is_none() {
                return Err(ProtocolError::Unsupported(
                    "firmware does not support ripple control (0x3C)",
                ));
            }
            let frame = build_frame(CMD_RIPPLE_CONTROL, 1, &[u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!("Scyrox64 RippleControl = {enabled} @ cmd 0x3C"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SensorMode(mode) => {
            let code = match mode {
                SensorMode::Standard => 0u8,
                SensorMode::Competitive => 1u8,
                _ => {
                    return Err(ProtocolError::InvalidParam(
                        "Scyrox64 supports only standard / competitive performance modes",
                    ));
                }
            };
            // Verified in `gaming.scyrox.net/app.js`: `simpleSetting.performance = [18, 1]`.
            let frame = build_frame(CMD_SET_PERFORMANCE, 1, &[code]);
            Ok(PlannedWrite {
                summary: format!(
                    "Scyrox64 Performance = {} (code {code}) @ cmd 0x12",
                    mode.cli_name()
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::Turbo20k(enabled) => {
            if info.turbo_20k.is_none() {
                return Err(ProtocolError::Unsupported(
                    "firmware did not advertise 20K FPS support (0x27)",
                ));
            }
            // Strictly `len = 0, data = [0|1]` per `gaming.scyrox.net/app.js` (`sample: [39, 0]`).
            let frame = build_frame(CMD_SAMPLE_20K, 0, &[u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!("Scyrox64 20K FPS = {enabled} (len=0) @ cmd 0x27"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
    }
}

/// Builds the exact 64-byte `Scyrox64` write frame(s) without sending anything (`--set-dry-run`).
pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    plan_write_with_snapshot(spec, info, None, param)
}

/// Checks whether a freshly read `DriverInfo` confirms the target `param` on `Scyrox64`.
pub fn driver_info_matches_param(info: &DriverInfo, param: WriteParam) -> bool {
    match param {
        WriteParam::ActiveDpiStage(stage) => info.active_dpi_stage == Some(stage),
        WriteParam::DpiStageValue { stage, dpi } => {
            let expected = align_dpi(dpi);
            let stage_ok = info
                .dpi_stages
                .as_ref()
                .and_then(|v| v.get(usize::from(stage.saturating_sub(1))))
                .copied()
                == Some(expected);
            let active_ok =
                info.active_dpi_stage == Some(stage) && info.active_dpi == Some(expected);
            stage_ok || active_ok
        }
        WriteParam::PollingRateHz(hz) => info.polling_rate_hz == Some(hz),
        WriteParam::LodTenthsMm(tenths) => info
            .lod_mm
            .is_some_and(|mm| (mm * 10.0).round() as u8 == tenths),
        WriteParam::SleepSecs(secs) => info.sleep_secs == Some(secs),
        WriteParam::DebounceMs(ms) => info.debounce_ms == Some(ms),
        WriteParam::MotionSync(en) => info.motion_sync == Some(en),
        WriteParam::AngleSnapping(en) => info.angle_snapping == Some(en),
        WriteParam::RippleControl(en) => info.ripple_control == Some(en),
        WriteParam::SensorMode(mode) => info.sensor_mode == Some(mode),
        WriteParam::Turbo20k(en) => info.turbo_20k == Some(en),
    }
}

fn send_write_frame_traced(dev: &HidHandle, req: &[u8; FRAME_LEN]) -> WriteTraceStep {
    let mut rx_frames: Vec<(u64, RawFrame)> = Vec::new();
    let started = Instant::now();
    let mut attempts = 0u8;
    let expected_cmd = req[1];

    for attempt in 1..=2u8 {
        attempts = attempt;
        let res = dev.transact(req, 600, |frame| {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            rx_frames.push((elapsed_ms, RawFrame::from_slice(frame)));
            if is_valid_reply(frame) && frame[1] == expected_cmd {
                Some(())
            } else {
                None
            }
        });
        if res.is_ok() {
            return WriteTraceStep {
                tx: RawFrame::from_slice(req),
                rx_frames,
                ack_matched: true,
                attempts,
            };
        }
        thread::sleep(Duration::from_millis(20));
    }

    WriteTraceStep {
        tx: RawFrame::from_slice(req),
        rx_frames,
        ack_matched: false,
        attempts,
    }
}

fn readback_after_write(
    coll: &HidCollection,
    spec: &DeviceSpec,
    needs_reconnect_delay: bool,
) -> Result<DriverInfo, ProtocolError> {
    if needs_reconnect_delay {
        thread::sleep(Duration::from_millis(220));
        for attempt in 0..3 {
            if let Ok(fresh) = read_driver_info(coll, spec)
                && fresh.polling_rate_hz.is_some()
            {
                return Ok(fresh);
            }
            if attempt >= 1 {
                for fresh_coll in enumerate_hid() {
                    if fresh_coll.vid == coll.vid
                        && fresh_coll.pid == coll.pid
                        && collection_matches(&fresh_coll, spec)
                        && let Ok(fresh) = read_driver_info(&fresh_coll, spec)
                        && fresh.polling_rate_hz.is_some()
                    {
                        return Ok(fresh);
                    }
                }
            }
            thread::sleep(Duration::from_millis(120));
        }
        read_driver_info(coll, spec)
    } else {
        thread::sleep(Duration::from_millis(50));
        match read_driver_info(coll, spec) {
            Ok(fresh) if fresh.polling_rate_hz.is_some() || fresh.active_dpi.is_some() => Ok(fresh),
            _ => {
                thread::sleep(Duration::from_millis(80));
                read_driver_info(coll, spec)
            }
        }
    }
}

/// Executes a verified `Scyrox64` write with live online check, pre-read DPI/XY preservation,
/// live `0x3C` ripple probe protection, TX/RX tracing, and post-write hardware readback.
pub fn write_param_with_trace(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    if !is_verified_scyrox64_pid(spec.brand, spec.pid) {
        return Err(ProtocolError::Unsupported(
            "Scyrox64 write disabled for unverified PID",
        ));
    }

    let planned;
    let mut steps = Vec::new();
    let mut ack_error: Option<String> = None;

    {
        let dev = HidHandle::open_rw(coll)?;

        // 1. In wireless mode (except V12M `0006`), confirm mouse is awake & linked via `0x2E`.
        if spec.connection == ConnectionMode::Wireless && spec.pid != 0x0006 {
            let (status, _) = query_status(&dev).map_err(|_| ProtocolError::WriteFailed {
                stage: "online",
                detail: "failed to query Scyrox 0x2E status",
            })?;
            if !status.connected {
                return Err(ProtocolError::WriteFailed {
                    stage: "online",
                    detail: "mouse offline or sleeping",
                });
            }
        }

        // 2. For DPI writes, read live profile + split-XY snapshot so untouched stages & X/Y survive.
        let live_snap = if matches!(
            param,
            WriteParam::ActiveDpiStage(_) | WriteParam::DpiStageValue { .. }
        ) {
            Some(
                read_profile_snapshot(&dev).ok_or(ProtocolError::WriteFailed {
                    stage: "online",
                    detail: "failed to read live Scyrox DPI profile",
                })?,
            )
        } else {
            None
        };

        // 3. For RippleControl (`0x3C`), probe live first — NEVER blindly write if unsupported!
        let mut live_info = info.clone();
        if matches!(param, WriteParam::RippleControl(_)) {
            let probed = probe_ripple_control(&dev);
            live_info.ripple_control = probed;
            if probed.is_none() {
                return Err(ProtocolError::Unsupported(
                    "firmware does not support ripple control (0x3C)",
                ));
            }
        }

        planned = plan_write_with_snapshot(spec, &live_info, live_snap.as_ref(), param)?;

        for raw in &planned.frames {
            let mut frame = [0u8; FRAME_LEN];
            frame.copy_from_slice(&raw.as_slice()[..FRAME_LEN]);
            let step = send_write_frame_traced(&dev, &frame);
            if !step.ack_matched && ack_error.is_none() {
                ack_error = Some(format!("ACK timeout @ cmd 0x{:02X}", frame[1]));
            }
            steps.push(step);
        }
    }

    let readback_info = readback_after_write(coll, spec, planned.needs_reconnect_delay).ok();
    let readback_matched = readback_info
        .as_ref()
        .is_some_and(|fresh| driver_info_matches_param(fresh, param));

    Ok(WriteTraceReport {
        planned,
        steps,
        ack_error,
        readback_info,
        readback_matched,
    })
}

/// Executes a verified `Scyrox64` write and reads back live `DriverInfo` to confirm hardware state.
pub fn write_param_and_readback(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let report = write_param_with_trace(coll, spec, info, param)?;

    if let Some(fresh) = report.readback_info {
        if report.readback_matched {
            return Ok(fresh);
        }
        if report.ack_error.is_some() {
            return Err(ProtocolError::WriteFailed {
                stage: "ack",
                detail: "no write ACK and readback unchanged",
            });
        }
        return Err(ProtocolError::WriteFailed {
            stage: "mismatch",
            detail: "hardware readback did not match target",
        });
    }

    Err(ProtocolError::WriteFailed {
        stage: if report.ack_error.is_some() {
            "ack"
        } else {
            "readback"
        },
        detail: "post-write readback failed",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_scyrox_v2_status_and_profile_packets() {
        let status = build_packet(&[CMD_DEVICE_STATUS, 0x00, 0x03]);
        assert_eq!(status[0], 0x08);
        assert_eq!(status[1], 0x2E);
        assert_eq!(status[2], 0x00);
        assert_eq!(status[3], 0x03);
        assert_eq!(status[63], (0x08u8).wrapping_add(0x2E).wrapping_add(0x03)); // 0x39

        let profile = build_packet(&[CMD_READ_PROFILES]);
        assert_eq!(profile[0], 0x08);
        assert_eq!(profile[1], 0x01);
        assert_eq!(profile[63], 0x09);
    }

    #[test]
    fn parses_status_and_profile_frames() {
        let mut st = [0u8; 64];
        st[0] = 0x08;
        st[1] = CMD_DEVICE_STATUS;
        st[4] = 82;
        st[5] = 1;
        st[6] = 1;
        st[12..14].copy_from_slice(&0x395Au16.to_le_bytes());
        st[14..16].copy_from_slice(&0x000Du16.to_le_bytes());
        st[63] = st[..63].iter().fold(0u8, |a, &b| a.wrapping_add(b));

        let parsed = parse_status(&st).unwrap();
        assert_eq!(parsed.battery, 82);
        assert!(parsed.charging);
        assert!(parsed.connected);
        assert_eq!(
            lookup_scyrox_v2_paired(parsed.paired_vid, parsed.paired_pid),
            Some("Scyrox V8s")
        );

        // Error bit at byte 62 must be rejected
        st[62] = 1;
        st[63] = st[..63].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        assert!(parse_status(&st).is_none());

        // Profile frame matching official S-Center 2.0 `protocol.js` layout:
        // 3 stages (400, 800, 1600), rate index 5 (4000 Hz), LOD code 3 (1.0 mm),
        // debounce 4 ms, sleep 60,000 ms (60s), MotionSync on.
        let mut prof = [0u8; 64];
        prof[0] = 0x08;
        prof[1] = CMD_READ_PROFILES;
        prof[3] = 38;
        prof[4] = 1;
        prof[5] = 1;
        prof[6] = 2; // stage 3 active
        prof[7] = 3; // 3 stages
        prof[8..10].copy_from_slice(&400u16.to_le_bytes());
        prof[10..12].copy_from_slice(&800u16.to_le_bytes());
        prof[12..14].copy_from_slice(&1600u16.to_le_bytes());
        prof[18] = 5; // index 5 => 4000 Hz
        prof[20] = 75;
        prof[23] = 3; // 0.7 + 0.3 = 1.0 mm
        prof[25] = 4; // 4 ms debounce
        prof[27..31].copy_from_slice(&60_000u32.to_le_bytes()); // 60 s sleep
        prof[31] = 1; // MotionSync ON
        prof[63] = prof[..63].iter().fold(0u8, |a, &b| a.wrapping_add(b));

        assert_eq!(parse_profile_battery(&prof), Some(75));
        let parsed = parse_profile_info(&prof, None, None).unwrap();
        assert_eq!(parsed.active_profile, 2);
        assert_eq!(parsed.active_dpi_stage, 3);
        assert_eq!(parsed.dpi_stages, vec![400, 800, 1600]);
        assert_eq!(parsed.polling_rate_hz, Some(4000));
        assert_eq!(parsed.lod_mm, Some(1.0));
        assert_eq!(parsed.debounce_ms, Some(4));
        assert_eq!(parsed.sleep_secs, Some(60));
        assert_eq!(parsed.motion_sync, Some(true));

        // Legacy u16 Hz encoding fallback still decodes cleanly too.
        assert_eq!(decode_polling_rate(0xA0, 0x0F), Some(4000));
        assert_eq!(decode_polling_rate(6, 0), Some(8000));
        assert_eq!(decode_polling_rate(0, 0), Some(125));
    }

    #[test]
    fn plans_exact_64b_scyrox64_write_frames_matching_official_protocol_js() {
        use crate::registry::{ProtocolKind, SensorKind};

        let spec = DeviceSpec {
            vid: 0x395A,
            pid: 0x000E,
            default_name: "Scyrox V8s",
            brand: Brand::Scyrox,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Scyrox64,
            default_sensor: SensorKind::Native,
        };
        let info = DriverInfo {
            active_profile: Some(1),
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200, 6400]),
            polling_rate_hz: Some(2000),
            lod_mm: Some(1.0),
            sleep_secs: Some(60),
            debounce_ms: Some(4),
            motion_sync: Some(false),
            angle_snapping: Some(false),
            ripple_control: None, // Simulates older firmware rejecting `0x3C` probe
            ..Default::default()
        };

        // Capabilities: native 1-DPI, 11 LOD stops, Ripple gated off when probe returned None.
        let caps = write_capabilities(&spec, &info);
        assert!(caps.writable);
        assert_eq!((caps.dpi_min, caps.dpi_max), (100, 50_000));
        assert_eq!(caps.dpi_fine_step, Some(1));
        assert_eq!(caps.lod_tenths_mm.len(), 11);
        assert!(caps.can_motion_sync && caps.can_angle_snapping);
        assert!(!caps.can_ripple_control);
        assert!(plan_write(&spec, &info, WriteParam::RippleControl(true)).is_err());

        // When probe confirmed Ripple (`Some(false)`), `0x3C` unlocks cleanly (`len=1, data=[1]`).
        let mut info_ripple = info.clone();
        info_ripple.ripple_control = Some(false);
        assert!(write_capabilities(&spec, &info_ripple).can_ripple_control);
        let rip = plan_write(&spec, &info_ripple, WriteParam::RippleControl(true)).unwrap();
        assert_eq!(
            &rip.frames[0].as_slice()[..5],
            &[0x08, 0x3C, 0x00, 0x01, 0x01]
        );
        assert!(is_valid_reply(rip.frames[0].as_slice()));

        // DPI 1-DPI value write preserves untouched stages (`cmd 0x0A, len 12`).
        let dpi = plan_write(
            &spec,
            &info,
            WriteParam::DpiStageValue { stage: 2, dpi: 783 },
        )
        .unwrap();
        assert_eq!(dpi.frames.len(), 1);
        let df = dpi.frames[0].as_slice();
        assert_eq!(&df[..6], &[0x08, 0x0A, 0x00, 0x0C, 0x01, 0x05]);
        assert_eq!(u16::from_le_bytes([df[6], df[7]]), 400);
        assert_eq!(u16::from_le_bytes([df[8], df[9]]), 783);
        assert_eq!(u16::from_le_bytes([df[10], df[11]]), 1600);
        assert!(is_valid_reply(df));

        // Split X/Y stage triggers synchronized `0x23` packet right after `0x0A`.
        let mut snap = ProfileSnapshot::from_driver_info(&info);
        snap.xy[1] = true;
        let dpi_xy = plan_write_with_snapshot(
            &spec,
            &info,
            Some(&snap),
            WriteParam::DpiStageValue { stage: 2, dpi: 815 },
        )
        .unwrap();
        assert_eq!(dpi_xy.frames.len(), 2);
        assert_eq!(dpi_xy.frames[0].as_slice()[1], CMD_SET_DPI);
        let xyf = dpi_xy.frames[1].as_slice();
        assert_eq!(&xyf[..5], &[0x08, CMD_AXIS_VALUES, 0x00, 5, 1]);
        assert_eq!(u16::from_le_bytes([xyf[9], xyf[10]]), 815);
        assert_eq!(u16::from_le_bytes([xyf[11], xyf[12]]), 815);
        assert!(is_valid_reply(xyf));

        // Polling 4000 Hz (`0x0C`, idx 5), LOD 1.2 mm (`0x11`, code 5), Sleep 60s (`0x15`, 60000ms),
        // Debounce 4ms (`0x13`, len=2, [4, 0]), MotionSync (`0x16`), AngleSnap (`0x28`, STRICT len=0!).
        let poll = plan_write(&spec, &info, WriteParam::PollingRateHz(4000)).unwrap();
        assert_eq!(
            &poll.frames[0].as_slice()[..5],
            &[0x08, 0x0C, 0x00, 0x01, 0x05]
        );
        let lod = plan_write(&spec, &info, WriteParam::LodTenthsMm(12)).unwrap();
        assert_eq!(
            &lod.frames[0].as_slice()[..5],
            &[0x08, 0x11, 0x00, 0x01, 0x05]
        );
        let slp = plan_write(&spec, &info, WriteParam::SleepSecs(60)).unwrap();
        assert_eq!(
            &slp.frames[0].as_slice()[..8],
            &[0x08, 0x15, 0x00, 0x04, 0x60, 0xEA, 0x00, 0x00]
        );
        let deb = plan_write(&spec, &info, WriteParam::DebounceMs(4)).unwrap();
        assert_eq!(
            &deb.frames[0].as_slice()[..6],
            &[0x08, 0x13, 0x00, 0x02, 0x04, 0x00]
        );
        let ms = plan_write(&spec, &info, WriteParam::MotionSync(true)).unwrap();
        assert_eq!(
            &ms.frames[0].as_slice()[..5],
            &[0x08, 0x16, 0x00, 0x01, 0x01]
        );
        let ang = plan_write(&spec, &info, WriteParam::AngleSnapping(true)).unwrap();
        assert_eq!(
            &ang.frames[0].as_slice()[..5],
            &[0x08, 0x28, 0x00, 0x00, 0x01]
        );
        assert!(is_valid_reply(ang.frames[0].as_slice()));

        // Unverified unknown PID stays safely read-only.
        let unknown = DeviceSpec {
            pid: 0x9999,
            ..spec
        };
        assert!(!write_capabilities(&unknown, &info).writable);
        assert!(plan_write(&unknown, &info, WriteParam::PollingRateHz(1000)).is_err());
    }

    #[test]
    fn perf_mode_and_20k_probe_gate_match_s_center_2_0() {
        use crate::registry::{ProtocolKind, SensorKind};

        // Profile config[24] decoding for Standard (0), Competitive (1), Extreme (2).
        let mut prof = [0u8; 64];
        prof[0] = 0x08;
        prof[1] = CMD_READ_PROFILES;
        prof[3] = 38;
        prof[4] = 0;
        prof[6] = 0;
        prof[7] = 1;
        prof[8..10].copy_from_slice(&800u16.to_le_bytes());
        prof[18] = 3; // 1000 Hz
        prof[24] = 1; // Competitive
        prof[63] = prof[..63].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        let parsed = parse_profile_info(&prof, None, None).unwrap();
        assert_eq!(parsed.sensor_mode, Some(SensorMode::Competitive));
        assert_eq!(parsed.raw_performance_byte, 1);

        prof[24] = 2;
        prof[63] = prof[..63].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        let parsed_ext = parse_profile_info(&prof, None, None).unwrap();
        assert_eq!(parsed_ext.sensor_mode, Some(SensorMode::Extreme));

        let spec = DeviceSpec {
            vid: 0x395A,
            pid: 0x000E,
            default_name: "Scyrox V8s",
            brand: Brand::Scyrox,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Scyrox64,
            default_sensor: SensorKind::Scyrox3955,
        };

        // Firmware advertising 0x27 sub-frame unlocks both SensorMode (0x12) and Turbo 20K (0x27 len=0).
        let info_with_20k = DriverInfo {
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: Some(false),
            ..Default::default()
        };
        let caps_on = write_capabilities(&spec, &info_with_20k);
        assert_eq!(
            caps_on.sensor_modes,
            vec![SensorMode::Standard, SensorMode::Competitive]
        );
        assert!(caps_on.can_turbo_20k);
        assert_eq!(caps_on.turbo_20k_lock, None);

        let perf_plan = plan_write(
            &spec,
            &info_with_20k,
            WriteParam::SensorMode(SensorMode::Competitive),
        )
        .unwrap();
        let pf = perf_plan.frames[0].as_slice();
        assert_eq!(&pf[..5], &[0x08, CMD_SET_PERFORMANCE, 0x00, 0x01, 0x01]);
        assert!(is_valid_reply(pf));

        // 0x27 MUST use len=0 (`[0x08, 0x27, 0x00, 0x00, 0|1]`) per official S-Center 2.0 protocol.js!
        let turbo_plan = plan_write(&spec, &info_with_20k, WriteParam::Turbo20k(true)).unwrap();
        let tf = turbo_plan.frames[0].as_slice();
        assert_eq!(&tf[..5], &[0x08, CMD_SAMPLE_20K, 0x00, 0x00, 0x01]);
        assert!(is_valid_reply(tf));

        // Firmware that did NOT send 0x27 in the profile stream must stay strictly protected.
        let info_no_20k = DriverInfo {
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: None,
            ..Default::default()
        };
        let caps_off = write_capabilities(&spec, &info_no_20k);
        assert!(!caps_off.can_turbo_20k);
        assert_eq!(caps_off.turbo_20k_lock, None);
        assert!(plan_write(&spec, &info_no_20k, WriteParam::Turbo20k(true)).is_err());
    }
}
