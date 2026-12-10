//! WLmouse (`VID 0x36A7`) HID protocol implementation.
//!
//! Covers two distinct hardware generations verified against `OpenMouse-Project/mouse-protocol`
//! (`src/drivers/wlmouse/hid.ts`, `src/wlmouse/beast-x-v2.ts`, `src/wlmouse/beast-x-4k.ts`),
//! `gm.wlmouse.gg` (`AppVer 1.0.47`, `Config/env-models.json`), `ferloom/Wireless-Device-Battery-Monitor`,
//! and `djnawara/mouse-gauge`:
//!
//! 1. **Mainstream Branch A (`ProtocolKind::Wlmouse`)**:
//!    - Transport: Vendor HID Feature Report ID `0` on `UsagePage 0xFFFF`, strictly `feature_len <= 65`
//!      (explicitly excluding the 512/513-byte LCD image transfer channel on Beast X V2 / Huan / Huan M).
//!    - Frame layout (64-byte CompX payload; prepended with `0x00` Report ID when `feature_len == 65`):
//!      `[0]=status (0x00 req / 0xA0 pending-sleep / 0xA1|0x02 ok / 0xA2 unsupported / 0xA3 busy)`,
//!      `[1]=0x00`, `[2]=target (0x00 dongle / 0x01 pairing / 0x02 mouse)`,
//!      `[3]=length`, `[4]=page (0x00 device / 0x01 profile)`, `[5]=command`, `[6..]=args/payload`.
//!    - Battery read (`read_battery()`): sends ONLY `cmd 0x83`, never wakes sleeping mice (`0xA0`),
//!      accepts `0xA2` ONLY for `0x83` when `pct <= 100`, clamps `100 -> 99` while charging, and
//!      ignores `0%` glitches.
//!    - Safe 7-parameter writes with post-write readback confirmation, split X/Y preservation,
//!      Huan/Huan M `0x97` temporary DPI read-only protection, `0x8C GetDPIMax` 30K/50K resolution,
//!      and `LODMulti` mode preservation.
//!
//! 2. **Gen.1 Beast X 4K (`ProtocolKind::Wlmouse4k`, `0xA887` / `0xA888`)**:
//!    - Transport: Interrupt Output/Input Report ID `0x04` (64 bytes, CRC-16/MODBUS).
//!    - Battery (`0x1A`) + settings block (`0x05`) read-only; writes strictly disabled.

use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidError, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PerfRawDiag, PlannedWrite, ProtocolError, RawFrame, SensorMode,
    WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep, collection_matches,
};
use crate::registry::{
    ConnectionMode, DeviceSpec, ProtocolKind, SensorKind, lookup_wlmouse_paired_pid,
    wlmouse_max_polling_hz,
};

// =============================================================================
// Branch A: Mainstream WLmouse CompX Feature Report 0 Constants
// =============================================================================

const TARGET_DONGLE: u8 = 0x00;
const TARGET_PAIRING: u8 = 0x01;
const TARGET_MOUSE: u8 = 0x02;

const PAGE_DEVICE: u8 = 0x00;
const PAGE_PROFILE: u8 = 0x01;

const STATUS_REQUEST: u8 = 0x00;
const STATUS_PENDING: u8 = 0xA0;
const STATUS_OK: u8 = 0xA1;
const STATUS_OK_ALT: u8 = 0x02;
const STATUS_UNSUPPORTED: u8 = 0xA2;
const STATUS_BUSY: u8 = 0xA3;

// Device page (0x00) commands
const CMD_GET_FIRMWARE: u8 = 0x81;
const CMD_GET_BATTERY: u8 = 0x83;
const CMD_GET_ACTIVE_PROFILE: u8 = 0x85;
const CMD_SET_SLEEP: u8 = 0x07;
const CMD_GET_SLEEP: u8 = 0x87;
const CMD_SET_DEBOUNCE: u8 = 0x08;
const CMD_GET_DEBOUNCE: u8 = 0x88;
const CMD_GET_PAIRED_PID: u8 = 0x8B;

// Profile page (0x01) commands
const CMD_SET_POLLING: u8 = 0x00;
const CMD_GET_POLLING: u8 = 0x80;
const CMD_SET_DPI_STAGES: u8 = 0x01;
const CMD_GET_DPI_STAGES: u8 = 0x81;
const CMD_SET_ACTIVE_STAGE: u8 = 0x02;
const CMD_GET_ACTIVE_STAGE: u8 = 0x82;
const CMD_SET_ANGLE_SNAP: u8 = 0x04;
const CMD_GET_ANGLE_SNAP: u8 = 0x84;
const CMD_SET_LOD: u8 = 0x08;
const CMD_GET_LOD: u8 = 0x88;
const CMD_SET_MOTION_SYNC: u8 = 0x09;
const CMD_GET_MOTION_SYNC: u8 = 0x89;
const CMD_SET_RIPPLE: u8 = 0x0A;
const CMD_GET_RIPPLE: u8 = 0x8A;
const CMD_SET_HYPER_MODE: u8 = 0x0B;
const CMD_GET_HYPER_MODE: u8 = 0x8B;
const CMD_GET_DPI_MAX: u8 = 0x8C;
const CMD_GET_SEPARATE_AXES: u8 = 0x8D;
const CMD_SET_TURBO_MODE: u8 = 0x13;
const CMD_GET_TURBO_MODE: u8 = 0x93;
const CMD_GET_SPECIAL_DPI: u8 = 0x97;

const DPI_MIN: u32 = 50;
const DPI_STAGE_MAX: usize = 6;
const DEBOUNCE_MAX_MS: u8 = 15;
const SLEEP_DISABLED_MIN: u16 = 0xFF00;
const LOD_MODE_STANDARD: u8 = 3;
const LOD_MODE_PRECISE: u8 = 11;

const POLLING_TABLE: &[(u8, u16)] = &[
    (0x08, 125),
    (0x04, 250),
    (0x02, 500),
    (0x01, 1000),
    (0x10, 1000),
    (0x20, 2000),
    (0x40, 4000),
    (0x80, 8000),
];

// =============================================================================
// Branch B: Gen.1 Beast X 4K Interrupt Report 0x04 Constants (Read-Only)
// =============================================================================

const W4K_REPORT_ID: u8 = 0x04;
const W4K_CMD_READ_SETTINGS: u8 = 0x05;
const W4K_CMD_BATTERY: u8 = 0x1A;
const W4K_CHUNK_LEN: usize = 24;
const W4K_SETTINGS_LEN: usize = 0x75;
const W4K_STAGE_LEN: usize = 9;
const W4K_STAGE_SLOTS: usize = 8;
const W4K_POLLING_RATES: [u16; 6] = [125, 250, 500, 1000, 2000, 4000];

// =============================================================================
// Pure Frame Builders & Codecs
// =============================================================================

/// Builds a 64-byte CompX Feature-0 request payload (excluding Win32's optional leading 0x00 report ID).
pub fn build_feature_payload(
    target: u8,
    page: u8,
    command: u8,
    length: u8,
    args: &[u8],
) -> [u8; 64] {
    let mut pkt = [0u8; 64];
    pkt[0] = STATUS_REQUEST;
    pkt[1] = 0x00;
    pkt[2] = target;
    pkt[3] = length;
    pkt[4] = page;
    pkt[5] = command;
    let copy_len = args.len().min(64 - 6);
    pkt[6..6 + copy_len].copy_from_slice(&args[..copy_len]);
    pkt
}

/// Formats a 64-byte payload into the exact buffer size expected by Win32 `HidD_SetFeature`.
fn wrap_for_feature_len(payload: &[u8; 64], feature_len: usize) -> Vec<u8> {
    if feature_len >= 65 {
        let mut buf = vec![0u8; feature_len];
        buf[0] = 0x00; // Report ID 0
        buf[1..65].copy_from_slice(payload);
        buf
    } else {
        payload[..feature_len.min(64)].to_vec()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedReply {
    Ok(Vec<u8>),
    Pending,
    Unsupported,
    Busy,
    NoMatch,
}

/// Parses a raw `HidD_GetFeature(0)` response (64 or 65 bytes), probing standard offsets `[1, 0, 2]`
/// to handle both report-ID-prefixed Win32 buffers and shifted firmware replies.
fn parse_feature_reply(raw: &[u8], page: u8, command: u8, allow_a2_battery: bool) -> ParsedReply {
    for &off in &[1usize, 0usize, 2usize] {
        if off + 6 > raw.len() {
            continue;
        }
        if raw[off + 4] != page || raw[off + 5] != command {
            continue;
        }
        let status = raw[off];
        if status == STATUS_OK || status == STATUS_OK_ALT {
            let reported = usize::from(raw[off + 3]);
            let avail = raw.len().saturating_sub(off + 6);
            let slice_len = if reported == 0 {
                0
            } else {
                reported.min(avail)
            };
            return ParsedReply::Ok(raw[off + 6..off + 6 + slice_len].to_vec());
        }
        if status == STATUS_UNSUPPORTED {
            // Strictly ONLY allow 0xA2 for `0x00/0x83` battery queries when `pct <= 100`
            // (confirmed in ferloom & mouse-gauge for certain WLmouse firmware builds).
            if allow_a2_battery
                && page == PAGE_DEVICE
                && command == CMD_GET_BATTERY
                && off + 8 <= raw.len()
                && raw[off + 7] <= 100
            {
                return ParsedReply::Ok(raw[off + 6..off + 8].to_vec());
            }
            return ParsedReply::Unsupported;
        }
        if status == STATUS_PENDING {
            return ParsedReply::Pending;
        }
        if status == STATUS_BUSY {
            return ParsedReply::Busy;
        }
    }

    // Some firmware builds return status `0xA0` (sleeping) or `0xA3` (busy) without echoing page/cmd.
    if raw.get(1) == Some(&STATUS_PENDING) || raw.first() == Some(&STATUS_PENDING) {
        return ParsedReply::Pending;
    }
    if raw.get(1) == Some(&STATUS_BUSY) || raw.first() == Some(&STATUS_BUSY) {
        return ParsedReply::Busy;
    }
    ParsedReply::NoMatch
}

/// Parses WLmouse battery payload `[charging_flag, raw_percent]` with official `gm.wlmouse.gg` rules:
/// - `charging && raw_pct == 100` -> clamped to `99`
/// - `raw_pct == 0` -> ignored (`None`) so spurious 0% glitches never pollute cache
/// - `raw_pct > 100` -> invalid (`None`)
pub fn decode_battery_payload(payload: &[u8]) -> Option<(Option<u8>, bool)> {
    if payload.len() < 2 {
        return None;
    }
    let charging = payload[0] != 0;
    let raw_pct = payload[1];
    if raw_pct > 100 {
        return None;
    }
    let percent = if raw_pct == 0 {
        None
    } else if charging && raw_pct == 100 {
        Some(99)
    } else {
        Some(raw_pct)
    };
    Some((percent, charging))
}

pub fn decode_polling_rate(code: u8) -> Option<u16> {
    POLLING_TABLE
        .iter()
        .find_map(|&(c, hz)| (c == code).then_some(hz))
}

pub fn encode_polling_rate(hz: u16) -> Option<u8> {
    match hz {
        125 => Some(0x08),
        250 => Some(0x04),
        500 => Some(0x02),
        1000 => Some(0x01),
        2000 => Some(0x20),
        4000 => Some(0x40),
        8000 => Some(0x80),
        _ => None,
    }
}

/// Encodes LOD in tenths of mm (`7..=20`, i.e., `0.7..=2.0 mm`) into the WLmouse wire byte.
pub fn encode_lod_tenths(tenths_mm: u8) -> Option<u8> {
    match tenths_mm {
        7..=9 => Some(tenths_mm | 0x80),
        10 => Some(0x01),
        11..=19 => Some((1 << 4) | (tenths_mm - 10)),
        20 => Some(0x02),
        _ => None,
    }
}

/// Decodes a WLmouse wire LOD byte back to millimetres (`0.7..=2.0`).
pub fn decode_lod_mm(code: u8) -> Option<f32> {
    if code == 0 {
        return None;
    }
    if code >= 0x80 {
        let tenths = code - 0x80;
        return (7..=9).contains(&tenths).then(|| f32::from(tenths) / 10.0);
    }
    if code == 1 || code == 2 {
        return Some(f32::from(code));
    }
    let whole = code >> 4;
    let frac = code & 0x0F;
    let tenths = whole.saturating_mul(10).saturating_add(frac);
    (7..=20).contains(&tenths).then(|| f32::from(tenths) / 10.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DpiPair {
    x: u32,
    y: u32,
}

fn decode_dpi_stages(payload: &[u8]) -> Vec<DpiPair> {
    if payload.len() < 2 {
        return Vec::new();
    }
    let count = usize::from(payload[1]).min(DPI_STAGE_MAX);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 2 + i * 4;
        if off + 3 >= payload.len() {
            break;
        }
        let x = u32::from(u16::from_be_bytes([payload[off], payload[off + 1]]));
        let y = u32::from(u16::from_be_bytes([payload[off + 2], payload[off + 3]]));
        if x > 0 {
            out.push(DpiPair {
                x,
                y: if y > 0 { y } else { x },
            });
        }
    }
    out
}

fn decode_sleep_secs(payload: &[u8]) -> Option<u16> {
    if payload.len() < 3 {
        return None;
    }
    let secs = u16::from_be_bytes([payload[1], payload[2]]);
    if secs == 0 || secs >= SLEEP_DISABLED_MIN {
        None
    } else {
        Some(secs)
    }
}

fn decode_firmware(payload: &[u8]) -> Option<String> {
    if payload.len() < 4 {
        return None;
    }
    if payload[0] == 0 && payload[1] == 0 && payload[2] == 0 && payload[3] == 0 {
        return None;
    }
    Some(format!(
        "v{}.{}.{}.{}",
        payload[0], payload[1], payload[2], payload[3]
    ))
}

fn sensor_dpi_limits(sensor: SensorKind, runtime_max: Option<u32>) -> (u32, u32, u32, Option<u32>) {
    let default_max = match sensor {
        SensorKind::Wlmouse50k => 50_000,
        SensorKind::Wlmouse26k => 26_000,
        _ => 30_000,
    };
    let max_dpi = runtime_max
        .filter(|&v| (10_000..=60_000).contains(&v))
        .unwrap_or(default_max);
    let is_1dpi = sensor == SensorKind::Wlmouse50k || max_dpi >= 40_000;
    if is_1dpi {
        (DPI_MIN, max_dpi, 10, Some(1))
    } else {
        (DPI_MIN, max_dpi, 50, None)
    }
}

/// Aligns `dpi` to the hardware-representable step (`1 DPI` for V2 / Huan M; `50 DPI` for 26K / 30K).
pub fn align_dpi(sensor: SensorKind, dpi: u32) -> u32 {
    align_dpi_with_max(sensor, None, dpi)
}

fn align_dpi_with_max(sensor: SensorKind, runtime_max: Option<u32>, dpi: u32) -> u32 {
    let (min_dpi, max_dpi, btn_step, fine) = sensor_dpi_limits(sensor, runtime_max);
    let clamped = dpi.clamp(min_dpi, max_dpi);
    if fine == Some(1) {
        clamped
    } else {
        let step = btn_step.max(1);
        ((clamped + step / 2) / step * step).clamp(min_dpi, max_dpi)
    }
}

/// Steps `current` DPI by signed `delta` (`±1` / `±10` on 1-DPI models; `±50` on 50-DPI models).
pub fn step_dpi_by(sensor: SensorKind, current: u32, delta: i32) -> u32 {
    let (min_dpi, max_dpi, btn_step, fine) = sensor_dpi_limits(sensor, None);
    let cur = align_dpi(sensor, current);
    if delta == 0 {
        return cur;
    }
    let step = if fine == Some(1) {
        delta.unsigned_abs().max(1)
    } else {
        btn_step.max(50)
    };
    let next = if delta > 0 {
        cur.saturating_add(step)
    } else {
        cur.saturating_sub(step)
    };
    align_dpi(sensor, next.clamp(min_dpi, max_dpi))
}

fn is_huan_family(pid: u16, detected_model: Option<&str>) -> bool {
    matches!(pid, 0xA863 | 0xA864 | 0xA859)
        || detected_model.is_some_and(|m| m.to_ascii_lowercase().contains("huan"))
}

// =============================================================================
// HID Feature Transport (Short-lived, Sleep-Safe)
// =============================================================================

enum FeatureExchange {
    Ok(Vec<u8>, RawFrame),
    Sleeping(Option<RawFrame>),
    Unsupported,
    Timeout,
}

fn feature_exchange(
    dev: &HidHandle,
    payload: &[u8; 64],
    page: u8,
    command: u8,
    allow_a2_battery: bool,
    sleep_safe_poll: bool,
    mut trace: Option<&mut WriteTraceStep>,
) -> Result<FeatureExchange, ProtocolError> {
    let tx_buf = wrap_for_feature_len(payload, dev.feature_len());
    let started = Instant::now();
    let max_resends: u8 = if sleep_safe_poll { 2 } else { 4 };
    let polls_per_send: usize = if sleep_safe_poll { 5 } else { 8 };
    let poll_delay = Duration::from_millis(if sleep_safe_poll { 35 } else { 25 });

    let mut last_raw: Option<RawFrame> = None;

    for attempt in 1..=max_resends {
        if let Some(step) = trace.as_deref_mut() {
            step.attempts = attempt;
        }
        dev.set_feature(&tx_buf)?;

        let mut saw_pending = false;
        let mut saw_busy = false;

        for _ in 0..polls_per_send {
            sleep(poll_delay);
            let raw = match dev.get_feature(0x00) {
                Ok(buf) => buf,
                Err(HidError::FeatureFailed(_)) => continue,
                Err(e) => return Err(ProtocolError::Hid(e)),
            };
            let frame = RawFrame::from_slice(&raw);
            last_raw = Some(frame);
            if let Some(step) = trace.as_deref_mut() {
                step.rx_frames
                    .push((started.elapsed().as_millis() as u64, frame));
            }
            match parse_feature_reply(&raw, page, command, allow_a2_battery) {
                ParsedReply::Ok(data) => {
                    if let Some(step) = trace.as_deref_mut() {
                        step.ack_matched = true;
                    }
                    return Ok(FeatureExchange::Ok(data, frame));
                }
                ParsedReply::Unsupported => return Ok(FeatureExchange::Unsupported),
                ParsedReply::Pending => {
                    saw_pending = true;
                    // For battery polls, `0xA0` indicates a sleeping mouse — never spam wake retries;
                    // allow only brief receiver relay polls inside the single initial request.
                }
                ParsedReply::Busy => {
                    saw_busy = true;
                    break;
                }
                ParsedReply::NoMatch => {}
            }
        }

        if sleep_safe_poll && saw_pending && !saw_busy {
            // Brief retry still `0xA0` -> mouse is sleeping; stop immediately without waking it.
            return Ok(FeatureExchange::Sleeping(last_raw));
        }
        if saw_busy {
            sleep(Duration::from_millis(30));
        }
    }

    if let Some(raw) = last_raw
        && matches!(
            parse_feature_reply(raw.as_slice(), page, command, allow_a2_battery),
            ParsedReply::Pending
        )
    {
        return Ok(FeatureExchange::Sleeping(Some(raw)));
    }
    Ok(FeatureExchange::Timeout)
}

fn feature_query_optional(
    dev: &HidHandle,
    target: u8,
    page: u8,
    command: u8,
    length: u8,
    args: &[u8],
) -> Option<Vec<u8>> {
    let payload = build_feature_payload(target, page, command, length, args);
    match feature_exchange(dev, &payload, page, command, false, false, None) {
        Ok(FeatureExchange::Ok(data, _)) => Some(data),
        _ => None,
    }
}

// =============================================================================
// Public API — Mainstream WLmouse (Branch A)
// =============================================================================

fn read_battery_on_handle(dev: &HidHandle) -> Result<BatteryInfo, ProtocolError> {
    let payload = build_feature_payload(TARGET_MOUSE, PAGE_DEVICE, CMD_GET_BATTERY, 0x02, &[]);
    match feature_exchange(
        dev,
        &payload,
        PAGE_DEVICE,
        CMD_GET_BATTERY,
        true,
        true,
        None,
    )? {
        FeatureExchange::Ok(data, raw_frame) => {
            let Some((percent, charging)) = decode_battery_payload(&data) else {
                return Ok(BatteryInfo::offline(None, None, Some(raw_frame)));
            };
            Ok(BatteryInfo {
                online: true,
                percent,
                voltage_percent: None,
                charging: Some(charging),
                voltage_mv: None,
                device_addr: None,
                detected_model: None,
                raw_battery: Some(raw_frame),
                raw_online: None,
            })
        }
        FeatureExchange::Sleeping(raw_frame) => Ok(BatteryInfo::offline(None, None, raw_frame)),
        FeatureExchange::Unsupported | FeatureExchange::Timeout => {
            Ok(BatteryInfo::offline(None, None, None))
        }
    }
}

pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    if !collection_matches(coll, spec) {
        return Err(ProtocolError::InvalidReply(
            "HID collection does not match WLmouse Feature 0 channel",
        ));
    }
    let dev = HidHandle::open_feature(coll)?;
    read_battery_on_handle(&dev)
}

fn read_driver_info_on_handle(
    dev: &HidHandle,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let mut info = DriverInfo::default();
    let mut sensor = spec.default_sensor;
    let mut effective_pid = spec.pid;

    // 1. Resolve paired mouse PID on wireless receivers (essential for shared 1K receiver `0xA882`).
    if spec.connection == ConnectionMode::Wireless
        && let Some(paired) = feature_query_optional(
            dev,
            TARGET_PAIRING,
            PAGE_DEVICE,
            CMD_GET_PAIRED_PID,
            0x06,
            &[0x02],
        )
        && paired.len() >= 6
    {
        let pid = u16::from_be_bytes([paired[4], paired[5]]);
        if let Some((model_name, paired_sensor)) = lookup_wlmouse_paired_pid(pid) {
            info.detected_model = Some(model_name);
            sensor = paired_sensor;
            effective_pid = pid;
        }
    }

    // 2. Probe `0x01/0x8C GetDPIMax` to distinguish Huan (30K) vs Huan M (50K) on shared `0xA863`
    //    dongle and confirm hardware DPI ceiling. Older models return `0xA2` and fall back cleanly.
    if let Some(max_data) =
        feature_query_optional(dev, TARGET_MOUSE, PAGE_PROFILE, CMD_GET_DPI_MAX, 0x02, &[])
        && max_data.len() >= 2
    {
        let dpi_max = u32::from(u16::from_be_bytes([max_data[0], max_data[1]]));
        if (10_000..=60_000).contains(&dpi_max) {
            info.wlmouse_dpi_max = Some(dpi_max);
            if dpi_max >= 40_000 {
                sensor = SensorKind::Wlmouse50k;
                if spec.pid == 0xA863 {
                    info.detected_model = Some("WLmouse Huan M");
                }
            } else if dpi_max <= 26_000 {
                sensor = SensorKind::Wlmouse26k;
            } else {
                sensor = SensorKind::Wlmouse30k;
                if spec.pid == 0xA863 {
                    info.detected_model = Some("WLmouse Huan");
                }
            }
        }
    }

    info.sensor_kind = Some(sensor);
    info.wlmouse_lod_multi = Some(sensor == SensorKind::Wlmouse50k);
    info.max_polling_rate_hz = Some(wlmouse_max_polling_hz(spec.pid, spec.connection));

    // 3. Firmware versions (mouse + dongle).
    if let Some(fw) =
        feature_query_optional(dev, TARGET_MOUSE, PAGE_DEVICE, CMD_GET_FIRMWARE, 0x10, &[])
    {
        info.mouse_firmware = decode_firmware(&fw);
    }
    if spec.connection == ConnectionMode::Wireless
        && let Some(dfw) =
            feature_query_optional(dev, TARGET_DONGLE, PAGE_DEVICE, CMD_GET_FIRMWARE, 0x10, &[])
    {
        info.dongle_firmware = decode_firmware(&dfw);
    }

    // 4. Active onboard profile (1-based; profile-scoped commands must address this exact slot).
    let profile = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_DEVICE,
        CMD_GET_ACTIVE_PROFILE,
        0x01,
        &[],
    )
    .and_then(|p| p.first().copied())
    .filter(|&p| (1..=8).contains(&p))
    .unwrap_or(1);
    info.active_profile = Some(profile);

    // 5. DPI stages (`0x01/0x81`), split X/Y (`0x01/0x8D`), active stage (`0x01/0x82`).
    let mut stage_pairs = Vec::new();
    if let Some(dpi_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_DPI_STAGES,
        0x0A,
        &[profile, DPI_STAGE_MAX as u8],
    ) {
        stage_pairs = decode_dpi_stages(&dpi_raw);
        if !stage_pairs.is_empty() {
            if stage_pairs.iter().any(|p| p.x != p.y) {
                info.wlmouse_separate_axes = true;
            }
            info.dpi_stages = Some(stage_pairs.iter().map(|p| p.x).collect());
        }
    }
    if let Some(xy_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_SEPARATE_AXES,
        0x02,
        &[profile],
    ) && xy_raw.get(1) == Some(&1)
    {
        info.wlmouse_separate_axes = true;
    }
    if let Some(act_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_ACTIVE_STAGE,
        0x02,
        &[profile],
    ) && let Some(&reported) = act_raw.get(1)
        && reported >= 1
    {
        let clamped = if stage_pairs.is_empty() {
            reported
        } else {
            reported.min(stage_pairs.len() as u8)
        };
        info.active_dpi_stage = Some(clamped);
        if let Some(pair) = stage_pairs.get(usize::from(clamped - 1)) {
            info.active_dpi = Some(pair.x);
        }
    }

    // 6. Huan / Huan M special temporary DPI mode (`0x01/0x97`): when flag != 0, report temp DPI
    //    and downgrade DPI editing to read-only so we never overwrite or conflict with special mode.
    if is_huan_family(effective_pid, info.detected_model)
        && let Some(spec_dpi) = feature_query_optional(
            dev,
            TARGET_MOUSE,
            PAGE_PROFILE,
            CMD_GET_SPECIAL_DPI,
            0x05,
            &[profile],
        )
        && spec_dpi.len() >= 6
        && spec_dpi[5] != 0
    {
        let temp_x = u32::from(u16::from_be_bytes([spec_dpi[1], spec_dpi[2]]));
        if temp_x > 0 {
            info.active_dpi = Some(temp_x);
        }
        info.wlmouse_temp_dpi_lock = true;
    }

    // 7. Polling rate (`0x01/0x80`), LOD (`0x01/0x88`), sleep (`0x00/0x87`), debounce (`0x00/0x88`).
    if let Some(pr_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_POLLING,
        0x02,
        &[profile],
    ) && let Some(&code) = pr_raw.get(1)
    {
        info.polling_rate_hz = decode_polling_rate(code);
    }

    if let Some(lod_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_LOD,
        0x03,
        &[profile],
    ) {
        if let Some(&code) = lod_raw.get(1) {
            info.lod_mm = decode_lod_mm(code);
        }
        info.wlmouse_lod_mode = lod_raw.get(2).copied();
    }

    if let Some(sl_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_DEVICE,
        CMD_GET_SLEEP,
        0x03,
        &[profile],
    ) {
        info.sleep_secs = decode_sleep_secs(&sl_raw);
    }

    if let Some(db_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_DEVICE,
        CMD_GET_DEBOUNCE,
        0x02,
        &[profile],
    ) && let Some(&ms) = db_raw.get(1)
        && ms <= DEBOUNCE_MAX_MS
    {
        info.debounce_ms = Some(ms);
    }

    // 8. Sensor toggles (`0x01/0x84` Angle Snapping, `0x01/0x89` Motion Sync, `0x01/0x8A` Ripple).
    if let Some(ang_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_ANGLE_SNAP,
        0x02,
        &[profile],
    ) && let Some(&v) = ang_raw.get(1)
    {
        info.angle_snapping = Some(v == 1);
    }

    if let Some(ms_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_MOTION_SYNC,
        0x02,
        &[profile],
    ) && let Some(&v) = ms_raw.get(1)
    {
        info.motion_sync = Some(v == 1);
    }

    if let Some(rp_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_RIPPLE,
        0x02,
        &[profile],
    ) && let Some(&v) = rp_raw.get(1)
    {
        info.ripple_control = Some(v == 1);
    }

    // 9. Performance mode (`0x01/0x8B` High-Speed) & 20K Turbo (`0x01/0x93` Tracking/Turbo).
    //    Unsupported models answer `0xA2`, which `feature_query_optional` cleanly maps to `None`.
    let mut perf_raw = PerfRawDiag::default();
    if let Some(hm_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_HYPER_MODE,
        0x02,
        &[profile],
    ) {
        perf_raw.set_mode("0x01/0x8B", &hm_raw);
        if let Some(&v) = hm_raw.get(1)
            && v <= 1
        {
            info.sensor_mode = Some(if v == 1 {
                SensorMode::HighSpeed
            } else {
                SensorMode::Standard
            });
        }
    }
    if let Some(tm_raw) = feature_query_optional(
        dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_GET_TURBO_MODE,
        0x02,
        &[profile],
    ) {
        perf_raw.set_turbo("0x01/0x93", &tm_raw);
        if let Some(&v) = tm_raw.get(1)
            && v <= 1
        {
            info.turbo_20k = Some(v == 1);
        }
    }
    if !perf_raw.is_empty() {
        info.perf_raw = Some(perf_raw);
    }

    Ok(info)
}

pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    if !collection_matches(coll, spec) {
        return Err(ProtocolError::InvalidReply(
            "HID collection does not match WLmouse Feature 0 channel",
        ));
    }
    let dev = HidHandle::open_feature(coll)?;
    read_driver_info_on_handle(&dev, spec)
}

/// Computes hardware-verified writable capabilities for mainstream `ProtocolKind::Wlmouse`.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if spec.protocol != ProtocolKind::Wlmouse {
        return WriteCaps::default();
    }
    if info.active_dpi.is_none()
        && info.polling_rate_hz.is_none()
        && info.lod_mm.is_none()
        && info.sleep_secs.is_none()
        && info.debounce_ms.is_none()
    {
        return WriteCaps::default();
    }

    let sensor = info.sensor_kind.unwrap_or(spec.default_sensor);
    let (dpi_min, dpi_max, dpi_button_step, dpi_fine_step) =
        sensor_dpi_limits(sensor, info.wlmouse_dpi_max);

    let can_edit_dpi =
        !info.wlmouse_temp_dpi_lock && info.dpi_stages.as_ref().is_some_and(|s| !s.is_empty());

    let rate_cap = info
        .max_polling_rate_hz
        .unwrap_or_else(|| wlmouse_max_polling_hz(spec.pid, spec.connection));
    let polling_rates = if info.polling_rate_hz.is_some() {
        [125u16, 250, 500, 1000, 2000, 4000, 8000]
            .into_iter()
            .filter(|&hz| hz <= rate_cap)
            .collect()
    } else {
        Vec::new()
    };

    let lod_multi = info
        .wlmouse_lod_multi
        .unwrap_or(sensor == SensorKind::Wlmouse50k);
    let lod_tenths_mm = if info.lod_mm.is_none() {
        Vec::new()
    } else if lod_multi {
        // Precise 0.1 mm stops ONLY when LODMulti == 1 (Beast X V2 / Huan M).
        (7..=17).collect()
    } else if sensor == SensorKind::Wlmouse26k {
        vec![10, 20]
    } else {
        vec![7, 10, 20]
    };

    let sleep_secs = if info.sleep_secs.is_some() {
        vec![30, 60, 120, 300, 600, 1800]
    } else {
        Vec::new()
    };

    let debounce_presets_ms = if info.debounce_ms.is_some() {
        vec![0, 1, 2, 4, 8, 12, 15]
    } else {
        Vec::new()
    };

    WriteCaps {
        writable: true,
        can_edit_dpi,
        dpi_min,
        dpi_max,
        dpi_button_step,
        dpi_fine_step,
        polling_rates,
        lod_tenths_mm,
        sleep_secs,
        debounce_presets_ms,
        debounce_max_ms: DEBOUNCE_MAX_MS,
        can_motion_sync: info.motion_sync.is_some(),
        can_angle_snapping: info.angle_snapping.is_some(),
        can_ripple_control: info.ripple_control.is_some(),
        sensor_modes: if info.sensor_mode.is_some() {
            vec![SensorMode::Standard, SensorMode::HighSpeed]
        } else {
            Vec::new()
        },
        sensor_mode_lock: None,
        can_turbo_20k: info.turbo_20k.is_some(),
        turbo_20k_lock: None,
        turbo_links_perf_mode: info.turbo_20k.is_some() && info.sensor_mode.is_some(),
    }
}

fn plan_write_with_stages(
    spec: &DeviceSpec,
    info: &DriverInfo,
    live_stages: Option<&[DpiPair]>,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if spec.protocol != ProtocolKind::Wlmouse {
        return Err(ProtocolError::Unsupported(
            "WLmouse writes are only supported on mainstream Feature 0 devices",
        ));
    }
    let caps = write_capabilities(spec, info);
    if !caps.writable {
        return Err(ProtocolError::Unsupported("device is currently read-only"));
    }
    let profile = info.active_profile.unwrap_or(1).clamp(1, 8);
    let sensor = info.sensor_kind.unwrap_or(spec.default_sensor);

    match param {
        WriteParam::ActiveDpiStage(stage) => {
            if !caps.can_edit_dpi {
                return Err(ProtocolError::Unsupported(
                    "DPI editing is locked (special temporary DPI mode active)",
                ));
            }
            let count = live_stages
                .map(|s| s.len())
                .or_else(|| info.dpi_stages.as_ref().map(Vec::len))
                .unwrap_or(0);
            if stage < 1 || usize::from(stage) > count {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_ACTIVE_STAGE,
                2,
                &[profile, stage],
            );
            Ok(PlannedWrite {
                summary: format!("WLmouse ActiveDpiStage = {stage}/{count} (profile {profile})"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            if !caps.can_edit_dpi {
                return Err(ProtocolError::Unsupported(
                    "DPI editing is locked (special temporary DPI mode active)",
                ));
            }
            let mut pairs: Vec<DpiPair> = if let Some(live) = live_stages {
                live.to_vec()
            } else {
                info.dpi_stages
                    .as_ref()
                    .map(|xs| xs.iter().map(|&x| DpiPair { x, y: x }).collect())
                    .unwrap_or_default()
            };
            if stage < 1 || usize::from(stage) > pairs.len() {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let aligned = align_dpi_with_max(sensor, info.wlmouse_dpi_max, dpi);
            let idx = usize::from(stage - 1);
            let prev = pairs[idx];
            let next_y = if info.wlmouse_separate_axes || prev.y != prev.x {
                prev.y
            } else {
                aligned
            };
            pairs[idx] = DpiPair {
                x: aligned,
                y: next_y,
            };

            let mut args = Vec::with_capacity(2 + pairs.len() * 4);
            args.push(profile);
            args.push(pairs.len() as u8);
            for p in &pairs {
                let x_be = (p.x as u16).to_be_bytes();
                let y_be = (p.y as u16).to_be_bytes();
                args.extend_from_slice(&x_be);
                args.extend_from_slice(&y_be);
            }
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_DPI_STAGES,
                args.len() as u8,
                &args,
            );
            Ok(PlannedWrite {
                summary: format!(
                    "WLmouse DPI stage {stage} = {aligned} (Y={next_y}, {} stages, profile {profile})",
                    pairs.len()
                ),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            if !caps.polling_rates.contains(&hz) {
                return Err(ProtocolError::InvalidParam(
                    "polling rate not supported by this WLmouse model/connection",
                ));
            }
            let code = encode_polling_rate(hz)
                .ok_or(ProtocolError::InvalidParam("invalid polling rate"))?;
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_POLLING,
                2,
                &[profile, code],
            );
            Ok(PlannedWrite {
                summary: format!(
                    "WLmouse PollingRate = {hz} Hz (code 0x{code:02X}, profile {profile})"
                ),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: true,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            if !caps.lod_tenths_mm.contains(&tenths) {
                return Err(ProtocolError::InvalidParam(
                    "LOD height not supported by this WLmouse model",
                ));
            }
            let code = encode_lod_tenths(tenths)
                .ok_or(ProtocolError::InvalidParam("invalid LOD value"))?;
            let lod_multi = info
                .wlmouse_lod_multi
                .unwrap_or(sensor == SensorKind::Wlmouse50k);
            let mode_byte = if lod_multi {
                // Preserve `mode` if already standard on a standard stop (`0.7`/`1.0`/`2.0`),
                // otherwise switch cleanly to precise mode (`11`) so 0.1 mm stops take effect.
                match info.wlmouse_lod_mode {
                    Some(LOD_MODE_STANDARD) if matches!(tenths, 7 | 10 | 20) => LOD_MODE_STANDARD,
                    _ => LOD_MODE_PRECISE,
                }
            } else {
                // Strictly preserve hardware mode byte when LODMulti == 0.
                info.wlmouse_lod_mode.unwrap_or(0)
            };
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_LOD,
                3,
                &[profile, code, mode_byte],
            );
            Ok(PlannedWrite {
                summary: format!(
                    "WLmouse LOD = {:.1} mm (code 0x{code:02X}, mode {mode_byte}, profile {profile})",
                    f32::from(tenths) / 10.0
                ),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SleepSecs(secs) => {
            if !caps.sleep_secs.contains(&secs) {
                return Err(ProtocolError::InvalidParam("sleep preset not supported"));
            }
            let [hi, lo] = secs.to_be_bytes();
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_DEVICE,
                CMD_SET_SLEEP,
                3,
                &[profile, hi, lo],
            );
            Ok(PlannedWrite {
                summary: format!("WLmouse Sleep = {secs} s (profile {profile})"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DebounceMs(ms) => {
            if caps.debounce_presets_ms.is_empty() || ms > caps.debounce_max_ms {
                return Err(ProtocolError::InvalidParam(
                    "debounce out of range (0..=15 ms)",
                ));
            }
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_DEVICE,
                CMD_SET_DEBOUNCE,
                2,
                &[profile, ms],
            );
            Ok(PlannedWrite {
                summary: format!("WLmouse Debounce = {ms} ms (profile {profile})"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::MotionSync(on) => {
            if !caps.can_motion_sync {
                return Err(ProtocolError::Unsupported("Motion Sync not supported"));
            }
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_MOTION_SYNC,
                2,
                &[profile, u8::from(on)],
            );
            Ok(PlannedWrite {
                summary: format!("WLmouse MotionSync = {on} (profile {profile})"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::AngleSnapping(on) => {
            if !caps.can_angle_snapping {
                return Err(ProtocolError::Unsupported("Angle Snapping not supported"));
            }
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_ANGLE_SNAP,
                2,
                &[profile, u8::from(on)],
            );
            Ok(PlannedWrite {
                summary: format!("WLmouse AngleSnapping = {on} (profile {profile})"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::RippleControl(on) => {
            if !caps.can_ripple_control {
                return Err(ProtocolError::Unsupported("Ripple Control not supported"));
            }
            let pkt = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_RIPPLE,
                2,
                &[profile, u8::from(on)],
            );
            Ok(PlannedWrite {
                summary: format!("WLmouse RippleControl = {on} (profile {profile})"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SensorMode(mode) => {
            if info.sensor_mode.is_none() {
                return Err(ProtocolError::Unsupported(
                    "High-Speed mode not supported on this WLmouse firmware",
                ));
            }
            let enable_high = match mode {
                SensorMode::Standard => false,
                SensorMode::HighSpeed => true,
                _ => {
                    return Err(ProtocolError::InvalidParam(
                        "WLmouse supports only standard / high sensor modes",
                    ));
                }
            };
            let mut frames = Vec::with_capacity(2);
            let clear_turbo = !enable_high && info.turbo_20k == Some(true);
            if clear_turbo {
                let p_turbo = build_feature_payload(
                    TARGET_MOUSE,
                    PAGE_PROFILE,
                    CMD_SET_TURBO_MODE,
                    2,
                    &[profile, 0],
                );
                frames.push(RawFrame::from_slice(&p_turbo));
            }
            let p_hyper = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_HYPER_MODE,
                2,
                &[profile, u8::from(enable_high)],
            );
            frames.push(RawFrame::from_slice(&p_hyper));
            let summary = if clear_turbo {
                format!(
                    "WLmouse High-Speed = false + Turbo = false (0x01/0x13 + 0x01/0x0B, profile {profile})"
                )
            } else {
                format!("WLmouse High-Speed = {enable_high} (0x01/0x0B, profile {profile})")
            };
            Ok(PlannedWrite {
                summary,
                frames,
                needs_reconnect_delay: false,
            })
        }
        WriteParam::Turbo20k(on) => {
            if !caps.can_turbo_20k {
                return Err(ProtocolError::Unsupported(
                    "20K Turbo mode not supported on this WLmouse firmware",
                ));
            }
            // Hardware constraint (`om_wl_driver_hid.ts` line 649): Turbo 20K only runs while
            // High-Speed mode (`0x01/0x0B`) is enabled, so enabling Turbo auto-enables High-Speed first.
            let mut frames = Vec::with_capacity(2);
            let enable_hyper =
                on && info.sensor_mode.is_some() && info.sensor_mode != Some(SensorMode::HighSpeed);
            if enable_hyper {
                let p_hyper = build_feature_payload(
                    TARGET_MOUSE,
                    PAGE_PROFILE,
                    CMD_SET_HYPER_MODE,
                    2,
                    &[profile, 1],
                );
                frames.push(RawFrame::from_slice(&p_hyper));
            }
            let p_turbo = build_feature_payload(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_SET_TURBO_MODE,
                2,
                &[profile, u8::from(on)],
            );
            frames.push(RawFrame::from_slice(&p_turbo));
            let summary = if enable_hyper {
                format!(
                    "WLmouse 20K Turbo = true (auto-enable High-Speed 0x01/0x0B + 0x01/0x13, profile {profile})"
                )
            } else {
                format!("WLmouse 20K Turbo = {on} (0x01/0x13, profile {profile})")
            };
            Ok(PlannedWrite {
                summary,
                frames,
                needs_reconnect_delay: false,
            })
        }
    }
}

pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    plan_write_with_stages(spec, info, None, param)
}

fn readback_matches(
    spec: &DeviceSpec,
    info: &DriverInfo,
    readback: &DriverInfo,
    param: WriteParam,
) -> bool {
    let sensor = info.sensor_kind.unwrap_or(spec.default_sensor);
    match param {
        WriteParam::ActiveDpiStage(stage) => readback.active_dpi_stage == Some(stage),
        WriteParam::DpiStageValue { stage, dpi } => {
            let expected = align_dpi_with_max(sensor, info.wlmouse_dpi_max, dpi);
            readback
                .dpi_stages
                .as_ref()
                .and_then(|s| s.get(usize::from(stage.saturating_sub(1))))
                .copied()
                == Some(expected)
        }
        WriteParam::PollingRateHz(hz) => readback.polling_rate_hz == Some(hz),
        WriteParam::LodTenthsMm(tenths) => readback
            .lod_mm
            .is_some_and(|mm| (mm * 10.0 - f32::from(tenths)).abs() < 0.05),
        WriteParam::SleepSecs(secs) => readback.sleep_secs == Some(secs),
        WriteParam::DebounceMs(ms) => readback.debounce_ms == Some(ms),
        WriteParam::MotionSync(on) => readback.motion_sync == Some(on),
        WriteParam::AngleSnapping(on) => readback.angle_snapping == Some(on),
        WriteParam::RippleControl(on) => readback.ripple_control == Some(on),
        WriteParam::SensorMode(mode) => readback.sensor_mode == Some(mode),
        WriteParam::Turbo20k(on) => {
            readback.turbo_20k == Some(on)
                && (!on || readback.sensor_mode != Some(SensorMode::Standard))
        }
    }
}

pub fn write_param_with_trace(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    if !collection_matches(coll, spec) || spec.protocol != ProtocolKind::Wlmouse {
        return Err(ProtocolError::Unsupported("invalid WLmouse write target"));
    }

    let dev = HidHandle::open_feature(coll)?;

    // 1. Pre-write online protection: never transmit writes to a sleeping mouse.
    let bat = read_battery_on_handle(&dev)?;
    if !bat.online {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "mouse is sleeping or offline",
        });
    }

    // 2. Refresh live active profile & (for DPI writes) full X/Y stage table + Huan 0x97 check.
    let mut live_info = info.clone();
    let profile = feature_query_optional(
        &dev,
        TARGET_MOUSE,
        PAGE_DEVICE,
        CMD_GET_ACTIVE_PROFILE,
        0x01,
        &[],
    )
    .and_then(|p| p.first().copied())
    .filter(|&p| (1..=8).contains(&p))
    .unwrap_or_else(|| info.active_profile.unwrap_or(1).clamp(1, 8));
    live_info.active_profile = Some(profile);

    let live_stages = if matches!(
        param,
        WriteParam::DpiStageValue { .. } | WriteParam::ActiveDpiStage(_)
    ) {
        if is_huan_family(spec.pid, live_info.detected_model)
            && let Some(spec_dpi) = feature_query_optional(
                &dev,
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_GET_SPECIAL_DPI,
                0x05,
                &[profile],
            )
            && spec_dpi.len() >= 6
            && spec_dpi[5] != 0
        {
            return Err(ProtocolError::Unsupported(
                "Huan special temporary DPI mode is active (read-only)",
            ));
        }
        feature_query_optional(
            &dev,
            TARGET_MOUSE,
            PAGE_PROFILE,
            CMD_GET_DPI_STAGES,
            0x0A,
            &[profile, DPI_STAGE_MAX as u8],
        )
        .map(|raw| decode_dpi_stages(&raw))
        .filter(|v| !v.is_empty())
    } else {
        None
    };

    if matches!(param, WriteParam::LodTenthsMm(_))
        && let Some(lod_raw) = feature_query_optional(
            &dev,
            TARGET_MOUSE,
            PAGE_PROFILE,
            CMD_GET_LOD,
            0x03,
            &[profile],
        )
    {
        live_info.wlmouse_lod_mode = lod_raw.get(2).copied();
    }

    if matches!(param, WriteParam::SensorMode(_) | WriteParam::Turbo20k(_)) {
        if let Some(hm_raw) = feature_query_optional(
            &dev,
            TARGET_MOUSE,
            PAGE_PROFILE,
            CMD_GET_HYPER_MODE,
            0x02,
            &[profile],
        ) && let Some(&v) = hm_raw.get(1)
            && v <= 1
        {
            live_info.sensor_mode = Some(if v == 1 {
                SensorMode::HighSpeed
            } else {
                SensorMode::Standard
            });
        }
        if let Some(tm_raw) = feature_query_optional(
            &dev,
            TARGET_MOUSE,
            PAGE_PROFILE,
            CMD_GET_TURBO_MODE,
            0x02,
            &[profile],
        ) && let Some(&v) = tm_raw.get(1)
            && v <= 1
        {
            live_info.turbo_20k = Some(v == 1);
        }
    }

    let planned = plan_write_with_stages(spec, &live_info, live_stages.as_deref(), param)?;
    let mut steps = Vec::with_capacity(planned.frames.len());
    let mut ack_error: Option<String> = None;

    for frame in &planned.frames {
        let mut payload = [0u8; 64];
        let src = frame.as_slice();
        payload[..src.len()].copy_from_slice(src);
        let page = payload[4];
        let cmd = payload[5];

        let mut step = WriteTraceStep {
            tx: *frame,
            rx_frames: Vec::new(),
            ack_matched: false,
            attempts: 0,
        };
        match feature_exchange(&dev, &payload, page, cmd, false, false, Some(&mut step)) {
            Ok(FeatureExchange::Ok(_, _)) => {}
            Ok(FeatureExchange::Unsupported) => {
                ack_error = Some("mouse returned 0xA2 (unsupported command)".to_string());
            }
            Ok(FeatureExchange::Sleeping(_)) => {
                ack_error = Some("mouse returned 0xA0 (sleeping)".to_string());
            }
            Ok(FeatureExchange::Timeout) => {
                ack_error = Some("no ACK received before timeout".to_string());
            }
            Err(e) => {
                ack_error = Some(e.to_string());
            }
        }
        steps.push(step);
        if ack_error.is_some() {
            break;
        }
    }

    if planned.needs_reconnect_delay {
        sleep(Duration::from_millis(160));
    } else {
        sleep(Duration::from_millis(45));
    }

    // 3. Post-write readback confirmation.
    let readback_info = read_driver_info_on_handle(&dev, spec).ok();
    let readback_matched = readback_info
        .as_ref()
        .is_some_and(|rb| readback_matches(spec, &live_info, rb, param));

    Ok(WriteTraceReport {
        planned,
        steps,
        ack_error,
        readback_info,
        readback_matched,
    })
}

pub fn write_param_and_readback(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let report = write_param_with_trace(coll, spec, info, param)?;
    if let Some(rb) = report.readback_info
        && report.readback_matched
    {
        return Ok(rb);
    }
    if report.ack_error.is_some() {
        return Err(ProtocolError::WriteFailed {
            stage: "ack",
            detail: "WLmouse command rejected or timed out",
        });
    }
    Err(ProtocolError::WriteFailed {
        stage: "mismatch",
        detail: "hardware readback did not match requested value",
    })
}

// =============================================================================
// Public API — Gen.1 Beast X 4K (`0xA887` / `0xA888`, Interrupt Report 0x04, Read-Only)
// =============================================================================

/// CRC-16/MODBUS over `bytes` (verified against `OpenMouse` `beast-x-4k.ts`).
pub fn w4k_crc16_modbus(bytes: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in bytes {
        crc ^= u16::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xA001;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

/// Encodes a 64-byte Report 4 output packet for Beast X 4K (`[0x04, crc_lo, crc_hi, cmd, len, addr_lo, addr_hi, 0, data...]`).
pub fn w4k_encode_request(command: u8, address: u16, data: &[u8], length: u8) -> [u8; 64] {
    let mut pkt = [0u8; 64];
    pkt[0] = W4K_REPORT_ID;
    pkt[3] = command;
    pkt[4] = length;
    pkt[5] = (address & 0xFF) as u8;
    pkt[6] = (address >> 8) as u8;
    let copy_len = data.len().min(W4K_CHUNK_LEN);
    pkt[8..8 + copy_len].copy_from_slice(&data[..copy_len]);
    let crc = w4k_crc16_modbus(&pkt[3..32]);
    pkt[1] = (crc & 0xFF) as u8;
    pkt[2] = (crc >> 8) as u8;
    pkt
}

/// Decodes a 117-byte (`0x75`) Beast X 4K profile settings block into `DriverInfo`.
pub fn w4k_decode_settings_block(block: &[u8]) -> Option<DriverInfo> {
    if block.len() < W4K_SETTINGS_LEN {
        return None;
    }
    let stage_count = usize::from(block[0x09]).clamp(1, W4K_STAGE_SLOTS);
    let active_idx = usize::from(block[0x0C]).min(stage_count - 1);
    let mut stages = Vec::with_capacity(stage_count);
    for stage in 0..stage_count {
        let x_off = 0x0E + stage * W4K_STAGE_LEN + 2;
        let dpi = u32::from(u16::from_le_bytes([block[x_off], block[x_off + 1]]));
        stages.push(dpi);
    }
    let active_dpi = stages.get(active_idx).copied();
    let polling_rate_hz = W4K_POLLING_RATES.get(usize::from(block[0x0B])).copied();
    let lod_mm = Some(if block[0x0D] == 1 { 2.0 } else { 1.0 });
    let sleep_raw = u16::from_le_bytes([block[0x56], block[0x57]]);
    let sleep_secs = (sleep_raw > 0).then_some(sleep_raw);
    let debounce_ms = Some(block[0x5A]);
    let motion_sync = Some(block[0x5C] == 1);
    let high_mode = block[0x0A] == 1;
    let mut perf_raw = PerfRawDiag::default();
    perf_raw.set_mode("4K[0x0A]", &[block[0x0A]]);

    Some(DriverInfo {
        detected_model: Some("WLmouse Beast X 4K"),
        active_dpi,
        active_dpi_stage: Some((active_idx + 1) as u8),
        dpi_stages: Some(stages),
        polling_rate_hz,
        lod_mm,
        sleep_secs,
        debounce_ms,
        motion_sync,
        sensor_mode: Some(if high_mode {
            SensorMode::HighSpeed
        } else {
            SensorMode::Standard
        }),
        perf_raw: Some(perf_raw),
        sensor_kind: Some(SensorKind::Wlmouse26k),
        max_polling_rate_hz: Some(4000),
        ..Default::default()
    })
}

fn w4k_transact_read(dev: &HidHandle, address: u16, length: u8) -> Result<Vec<u8>, ProtocolError> {
    let req = w4k_encode_request(W4K_CMD_READ_SETTINGS, address, &[], length);
    let reply = dev.transact(&req, 450, |rx| {
        if rx.len() < 32 || rx[0] != W4K_REPORT_ID {
            return None;
        }
        let cmd = rx[3];
        let rx_addr = u16::from_le_bytes([rx[5], rx[6]]);
        if cmd != W4K_CMD_READ_SETTINGS || rx_addr != address {
            return None;
        }
        let status = rx[7];
        if status == 0xFE || status == 0xFF {
            return None;
        }
        let rx_len = usize::from(rx[4]).min(W4K_CHUNK_LEN);
        if rx.len() < 8 + rx_len {
            return None;
        }
        Some(rx[8..8 + rx_len].to_vec())
    })?;
    Ok(reply)
}

/// Gen.1 Beast X 4K (`0xA887`/`0xA888`) battery query via Interrupt `0x1A` (read-only).
pub fn read_battery_4k(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<BatteryInfo, ProtocolError> {
    if !collection_matches(coll, spec) {
        return Err(ProtocolError::InvalidReply(
            "HID collection does not match WLmouse Beast X 4K Report 4 channel",
        ));
    }
    let dev = HidHandle::open_rw(coll)?;

    // Attempt 1: raw `0x04 ... 0x1A` format verified by `djnawara/mouse-gauge`.
    let mut raw_req = [0u8; 64];
    raw_req[0] = W4K_REPORT_ID;
    raw_req[3] = W4K_CMD_BATTERY;
    // Attempt 2 fallback: CRC-16/MODBUS encoded `0x1A` packet.
    let crc_req = w4k_encode_request(W4K_CMD_BATTERY, 0, &[], 0);

    for req in [&raw_req, &crc_req] {
        if let Ok((pct, raw_frame)) = dev.transact(req, 260, |rx| {
            if rx.len() < 9 || (rx[0] != W4K_REPORT_ID && rx[0] != 0x00) {
                return None;
            }
            let pct = rx[8];
            (1..=100)
                .contains(&pct)
                .then(|| (pct, RawFrame::from_slice(rx)))
        }) {
            return Ok(BatteryInfo {
                online: true,
                percent: Some(pct),
                voltage_percent: None,
                charging: None,
                voltage_mv: None,
                device_addr: None,
                detected_model: Some("WLmouse Beast X 4K"),
                raw_battery: Some(raw_frame),
                raw_online: None,
            });
        }
    }

    Ok(BatteryInfo::offline(None, None, None))
}

/// Gen.1 Beast X 4K (`0xA887`/`0xA888`) read-only settings read via Report 4 `0x05`.
pub fn read_driver_info_4k(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    if !collection_matches(coll, spec) {
        return Err(ProtocolError::InvalidReply(
            "HID collection does not match WLmouse Beast X 4K Report 4 channel",
        ));
    }
    let dev = HidHandle::open_rw(coll)?;
    let profile_bytes = w4k_transact_read(&dev, 0, 1)?;
    let profile = profile_bytes.first().copied().unwrap_or(0);
    if profile > 7 {
        return Err(ProtocolError::InvalidReply(
            "Beast X 4K reported invalid profile index",
        ));
    }
    let base = u16::from(profile) << 7;
    let mut block = [0u8; W4K_SETTINGS_LEN];
    let mut offset = 0usize;
    while offset < W4K_SETTINGS_LEN {
        let len = (W4K_SETTINGS_LEN - offset).min(W4K_CHUNK_LEN);
        let chunk = w4k_transact_read(&dev, base + offset as u16, len as u8)?;
        if chunk.len() < len {
            return Err(ProtocolError::InvalidReply(
                "Beast X 4K returned short settings chunk",
            ));
        }
        block[offset..offset + len].copy_from_slice(&chunk[..len]);
        offset += len;
    }

    let mut info = w4k_decode_settings_block(&block).ok_or(ProtocolError::InvalidReply(
        "failed to decode Beast X 4K block",
    ))?;
    info.active_profile = Some(profile + 1);
    info.max_polling_rate_hz = Some(wlmouse_max_polling_hz(spec.pid, spec.connection));
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, VID_WLMOUSE};

    fn sample_spec(pid: u16, conn: ConnectionMode, sensor: SensorKind) -> DeviceSpec {
        DeviceSpec {
            vid: VID_WLMOUSE,
            pid,
            default_name: "WLmouse Sample",
            brand: Brand::Wlmouse,
            connection: conn,
            protocol: ProtocolKind::Wlmouse,
            default_sensor: sensor,
        }
    }

    #[test]
    fn battery_reply_handles_offsets_a1_a2_sleep_clamp_and_zero_glitch() {
        // Offset 1 (standard Win32 65B GetFeature with leading 0x00 report ID), status 0xA1
        let mut r = [0u8; 65];
        r[1..9].copy_from_slice(&[0xA1, 0x00, 0x02, 0x02, 0x00, 0x83, 0x00, 0x4D]);
        assert_eq!(
            parse_feature_reply(&r, PAGE_DEVICE, CMD_GET_BATTERY, true),
            ParsedReply::Ok(vec![0x00, 0x4D])
        );
        assert_eq!(decode_battery_payload(&[0x00, 77]), Some((Some(77), false)));

        // Status 0xA2 allowed ONLY for 0x83 battery when pct <= 100
        let mut r_a2 = [0u8; 65];
        r_a2[1..9].copy_from_slice(&[0xA2, 0x00, 0x02, 0x02, 0x00, 0x83, 0x01, 100]);
        assert_eq!(
            parse_feature_reply(&r_a2, PAGE_DEVICE, CMD_GET_BATTERY, true),
            ParsedReply::Ok(vec![0x01, 100])
        );
        // Charging + 100% clamped to 99% per gm.wlmouse.gg
        assert_eq!(decode_battery_payload(&[0x01, 100]), Some((Some(99), true)));
        // 0% glitch ignored
        assert_eq!(decode_battery_payload(&[0x00, 0]), Some((None, false)));

        // Status 0xA2 strictly rejected on non-battery commands (e.g. 0x01/0x8A ripple)
        let mut r_unsup = [0u8; 65];
        r_unsup[1..9].copy_from_slice(&[0xA2, 0x00, 0x02, 0x02, 0x01, 0x8A, 0x01, 0x00]);
        assert_eq!(
            parse_feature_reply(&r_unsup, PAGE_PROFILE, CMD_GET_RIPPLE, false),
            ParsedReply::Unsupported
        );

        // Status 0xA0 -> Pending / sleeping
        let mut r_sleep = [0u8; 65];
        r_sleep[1] = 0xA0;
        assert_eq!(
            parse_feature_reply(&r_sleep, PAGE_DEVICE, CMD_GET_BATTERY, true),
            ParsedReply::Pending
        );
    }

    #[test]
    fn lod_codec_matches_openmouse_beast_x_v2_vectors() {
        assert_eq!(encode_lod_tenths(7), Some(0x87));
        assert_eq!(encode_lod_tenths(8), Some(0x88));
        assert_eq!(encode_lod_tenths(9), Some(0x89));
        assert_eq!(encode_lod_tenths(10), Some(0x01));
        assert_eq!(encode_lod_tenths(11), Some(0x11));
        assert_eq!(encode_lod_tenths(15), Some(0x15));
        assert_eq!(encode_lod_tenths(19), Some(0x19));
        assert_eq!(encode_lod_tenths(20), Some(0x02));
        assert_eq!(encode_lod_tenths(6), None);
        assert_eq!(encode_lod_tenths(21), None);

        for tenths in 7..=20u8 {
            let code = encode_lod_tenths(tenths).unwrap();
            let mm = decode_lod_mm(code).unwrap();
            assert!((mm * 10.0 - f32::from(tenths)).abs() < 0.01);
        }
    }

    #[test]
    fn beast_x_v2_and_huan_m_expose_1dpi_and_lod_multi_while_30k_and_temp_dpi_lock_stay_safe() {
        let v2_spec = sample_spec(0xA856, ConnectionMode::Wireless, SensorKind::Wlmouse50k);
        let v2_info = DriverInfo {
            active_profile: Some(2),
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200]),
            polling_rate_hz: Some(1000),
            lod_mm: Some(1.0),
            sleep_secs: Some(60),
            debounce_ms: Some(2),
            motion_sync: Some(false),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            sensor_kind: Some(SensorKind::Wlmouse50k),
            max_polling_rate_hz: Some(8000),
            wlmouse_lod_mode: Some(LOD_MODE_STANDARD),
            wlmouse_lod_multi: Some(true),
            wlmouse_dpi_max: Some(50_000),
            ..Default::default()
        };
        let caps = write_capabilities(&v2_spec, &v2_info);
        assert!(caps.writable && caps.can_edit_dpi);
        assert_eq!(caps.dpi_max, 50_000);
        assert_eq!(caps.dpi_button_step, 10);
        assert_eq!(caps.dpi_fine_step, Some(1));
        assert_eq!(caps.lod_tenths_mm, (7..=17).collect::<Vec<u8>>());

        // Plan DPI 1-step edit on profile 2, stage 2 -> preserves all 4 stages & writes 781
        let plan_dpi = plan_write(
            &v2_spec,
            &v2_info,
            WriteParam::DpiStageValue { stage: 2, dpi: 781 },
        )
        .unwrap();
        let f = plan_dpi.frames[0].as_slice();
        assert_eq!(&f[0..8], &[0x00, 0x00, 0x02, 18, 0x01, 0x01, 0x02, 0x04]);
        // Stage 2 X/Y starts at offset 8 + 4 = 12
        assert_eq!(u16::from_be_bytes([f[12], f[13]]), 781);
        assert_eq!(u16::from_be_bytes([f[14], f[15]]), 781);

        // Precise LOD 1.3 mm switches mode byte to 11 (`0x0B`), code `0x13`
        let plan_lod = plan_write(&v2_spec, &v2_info, WriteParam::LodTenthsMm(13)).unwrap();
        let fl = plan_lod.frames[0].as_slice();
        assert_eq!(&fl[2..9], &[0x02, 0x03, 0x01, 0x08, 0x02, 0x13, 11]);

        // Huan in 0x97 special temporary DPI mode locks DPI write while keeping polling/LOD writable
        let mut huan_locked = v2_info.clone();
        huan_locked.wlmouse_temp_dpi_lock = true;
        let huan_caps = write_capabilities(&v2_spec, &huan_locked);
        assert!(huan_caps.writable);
        assert!(!huan_caps.can_edit_dpi);
        assert!(plan_write(&v2_spec, &huan_locked, WriteParam::ActiveDpiStage(1)).is_err());
        assert!(plan_write(&v2_spec, &huan_locked, WriteParam::PollingRateHz(2000)).is_ok());

        // 1K receiver caps polling rate at 1000 Hz, and non-LODMulti preserves mode byte & 3 stops
        let r1k_spec = sample_spec(0xA882, ConnectionMode::Wireless, SensorKind::Wlmouse30k);
        let r1k_info = DriverInfo {
            active_profile: Some(1),
            active_dpi: Some(800),
            active_dpi_stage: Some(1),
            dpi_stages: Some(vec![800, 1600]),
            polling_rate_hz: Some(1000),
            lod_mm: Some(1.0),
            sensor_kind: Some(SensorKind::Wlmouse30k),
            max_polling_rate_hz: Some(1000),
            wlmouse_lod_mode: Some(0),
            wlmouse_lod_multi: Some(false),
            ..Default::default()
        };
        let r1k_caps = write_capabilities(&r1k_spec, &r1k_info);
        assert_eq!(r1k_caps.polling_rates, vec![125, 250, 500, 1000]);
        assert_eq!(r1k_caps.dpi_fine_step, None);
        assert_eq!(r1k_caps.dpi_button_step, 50);
        assert_eq!(r1k_caps.lod_tenths_mm, vec![7, 10, 20]);
        assert!(plan_write(&r1k_spec, &r1k_info, WriteParam::PollingRateHz(4000)).is_err());
        let lod_std = plan_write(&r1k_spec, &r1k_info, WriteParam::LodTenthsMm(7)).unwrap();
        assert_eq!(
            &lod_std.frames[0].as_slice()[2..9],
            &[0x02, 0x03, 0x01, 0x08, 0x01, 0x87, 0]
        );
    }

    #[test]
    fn split_xy_axes_are_preserved_when_editing_x_dpi() {
        let spec = sample_spec(0xA863, ConnectionMode::Wireless, SensorKind::Wlmouse30k);
        let info = DriverInfo {
            active_profile: Some(1),
            active_dpi: Some(1600),
            active_dpi_stage: Some(1),
            dpi_stages: Some(vec![1600]),
            wlmouse_separate_axes: true,
            sensor_kind: Some(SensorKind::Wlmouse30k),
            ..Default::default()
        };
        let live = [DpiPair { x: 1600, y: 800 }];
        let planned = plan_write_with_stages(
            &spec,
            &info,
            Some(&live),
            WriteParam::DpiStageValue {
                stage: 1,
                dpi: 3200,
            },
        )
        .unwrap();
        let f = planned.frames[0].as_slice();
        assert_eq!(u16::from_be_bytes([f[8], f[9]]), 3200);
        assert_eq!(u16::from_be_bytes([f[10], f[11]]), 800);
    }

    #[test]
    fn beast_x_4k_crc_and_settings_decode_match_openmouse_capture() {
        // Verified against OpenMouse `beast-x-4k-hid.test.ts` vectors
        assert_eq!(
            &w4k_encode_request(0xAA, 0, &[], 0)[1..4],
            &[0x6B, 0x6B, 0xAA]
        );
        assert_eq!(
            &w4k_encode_request(0x01, 0, &[], 0)[1..4],
            &[0x2B, 0xBF, 0x01]
        );
        assert_eq!(
            &w4k_encode_request(0x02, 0, &[], 0)[1..4],
            &[0x6B, 0xBD, 0x02]
        );

        let captured: [u8; W4K_SETTINGS_LEN] = [
            0x00, 0x00, 0x04, 0x01, 0x00, 0x00, 0xee, 0x00, 0xf1, 0x01, 0x00, 0x03, 0x00, 0x00,
            0x01, 0x00, 0xe8, 0x03, 0x40, 0x06, 0xfe, 0x01, 0xfb, 0x01, 0x00, 0x20, 0x03, 0x80,
            0x0c, 0x00, 0x00, 0xff, 0x01, 0x00, 0x40, 0x06, 0x88, 0x13, 0xff, 0x00, 0x00, 0x01,
            0x00, 0x80, 0x0c, 0x64, 0x19, 0x9d, 0x00, 0x7e, 0x01, 0x00, 0x00, 0x19, 0x90, 0x01,
            0x14, 0xff, 0xff, 0x01, 0x00, 0xe0, 0x2e, 0x90, 0x01, 0xff, 0x61, 0x00, 0x01, 0x00,
            0x80, 0x3e, 0x90, 0x01, 0xff, 0xa1, 0x50, 0x01, 0x00, 0x90, 0x65, 0x90, 0x01, 0x96,
            0xc8, 0xfe, 0x1e, 0x00, 0x58, 0x02, 0x0a, 0x00, 0x00, 0x80, 0x07, 0x38, 0x04, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let decoded = w4k_decode_settings_block(&captured).unwrap();
        assert_eq!(decoded.dpi_stages, Some(vec![1000]));
        assert_eq!(decoded.active_dpi, Some(1000));
        assert_eq!(decoded.polling_rate_hz, Some(1000));
        assert_eq!(decoded.lod_mm, Some(1.0));
        assert_eq!(decoded.sleep_secs, Some(30));
        assert_eq!(decoded.debounce_ms, Some(10));
        assert_eq!(decoded.motion_sync, Some(false));
    }

    #[test]
    fn screen_512b_channel_is_strictly_excluded_by_collection_matcher() {
        let v2_spec = sample_spec(0xA856, ConnectionMode::Wireless, SensorKind::Wlmouse50k);
        let ctrl_coll = HidCollection {
            path: String::new(),
            vid: VID_WLMOUSE,
            pid: 0xA856,
            version_number: 0,
            interface: Some(2),
            usage_page: 0xFFFF,
            usage: 0x0000,
            input_len: 0,
            output_len: 0,
            feature_len: 65,
            product: String::new(),
            manufacturer: String::new(),
        };
        let lcd_512_coll = HidCollection {
            feature_len: 513,
            ..ctrl_coll.clone()
        };
        assert!(collection_matches(&ctrl_coll, &v2_spec));
        assert!(!collection_matches(&lcd_512_coll, &v2_spec));
    }

    #[test]
    fn hyper_mode_turbo_linkage_a2_degradation_and_4k_readonly() {
        use crate::protocol::PerfLockReason;

        let v2_spec = sample_spec(0xA856, ConnectionMode::Wireless, SensorKind::Wlmouse50k);
        let mut info = DriverInfo {
            active_profile: Some(2),
            active_dpi: Some(800),
            polling_rate_hz: Some(1000),
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: Some(false),
            ..Default::default()
        };

        let caps = write_capabilities(&v2_spec, &info);
        assert_eq!(
            caps.sensor_modes,
            vec![SensorMode::Standard, SensorMode::HighSpeed]
        );
        assert!(caps.can_turbo_20k);
        assert!(caps.turbo_links_perf_mode);

        // Enabling Turbo 20K while Standard automatically precedes 0x01/0x13 with 0x01/0x0B (High-Speed ON).
        let plan_link_on = plan_write(&v2_spec, &info, WriteParam::Turbo20k(true)).unwrap();
        assert_eq!(plan_link_on.frames.len(), 2);
        assert_eq!(
            &plan_link_on.frames[0].as_slice()[..8],
            &[
                0x00,
                0x00,
                TARGET_MOUSE,
                0x02,
                PAGE_PROFILE,
                CMD_SET_HYPER_MODE,
                0x02,
                0x01
            ]
        );
        assert_eq!(
            &plan_link_on.frames[1].as_slice()[..8],
            &[
                0x00,
                0x00,
                TARGET_MOUSE,
                0x02,
                PAGE_PROFILE,
                CMD_SET_TURBO_MODE,
                0x02,
                0x01
            ]
        );

        // When High-Speed is already ON, enabling Turbo only sends 0x01/0x13.
        info.sensor_mode = Some(SensorMode::HighSpeed);
        let plan_turbo_only = plan_write(&v2_spec, &info, WriteParam::Turbo20k(true)).unwrap();
        assert_eq!(plan_turbo_only.frames.len(), 1);
        assert_eq!(plan_turbo_only.frames[0].as_slice()[5], CMD_SET_TURBO_MODE);

        // Turning High-Speed OFF while Turbo is ON automatically turns Turbo OFF first ([0x13=0, 0x0B=0]).
        info.turbo_20k = Some(true);
        let plan_link_off = plan_write(
            &v2_spec,
            &info,
            WriteParam::SensorMode(SensorMode::Standard),
        )
        .unwrap();
        assert_eq!(plan_link_off.frames.len(), 2);
        assert_eq!(
            &plan_link_off.frames[0].as_slice()[..8],
            &[
                0x00,
                0x00,
                TARGET_MOUSE,
                0x02,
                PAGE_PROFILE,
                CMD_SET_TURBO_MODE,
                0x02,
                0x00
            ]
        );
        assert_eq!(
            &plan_link_off.frames[1].as_slice()[..8],
            &[
                0x00,
                0x00,
                TARGET_MOUSE,
                0x02,
                PAGE_PROFILE,
                CMD_SET_HYPER_MODE,
                0x02,
                0x00
            ]
        );

        // Readback verification enforces linkage consistency.
        let mut rb = info.clone();
        rb.sensor_mode = Some(SensorMode::Standard);
        rb.turbo_20k = Some(true);
        assert!(!readback_matches(
            &v2_spec,
            &info,
            &rb,
            WriteParam::Turbo20k(true)
        ));
        rb.sensor_mode = Some(SensorMode::HighSpeed);
        assert!(readback_matches(
            &v2_spec,
            &info,
            &rb,
            WriteParam::Turbo20k(true)
        ));

        // Firmware returning 0xA2 (`None`) cleanly degrades to unsupported without sending writes.
        let unsupported_info = DriverInfo {
            active_dpi: Some(800),
            polling_rate_hz: Some(1000),
            sensor_mode: None,
            turbo_20k: None,
            ..Default::default()
        };
        let caps_a2 = write_capabilities(&v2_spec, &unsupported_info);
        assert!(caps_a2.writable);
        assert!(caps_a2.sensor_modes.is_empty());
        assert!(!caps_a2.can_turbo_20k);
        assert!(!caps_a2.turbo_links_perf_mode);
        assert!(
            plan_write(
                &v2_spec,
                &unsupported_info,
                WriteParam::SensorMode(SensorMode::HighSpeed)
            )
            .is_err()
        );
        assert!(plan_write(&v2_spec, &unsupported_info, WriteParam::Turbo20k(true)).is_err());

        // Gen.1 Beast X 4K decodes block[0x0A] (highMode) cleanly as strictly read-only.
        let mut blk = [0u8; W4K_SETTINGS_LEN];
        blk[0x0A] = 1;
        blk[0x0B] = 1; // 1000 Hz
        let dec_4k = w4k_decode_settings_block(&blk).unwrap();
        assert_eq!(dec_4k.sensor_mode, Some(SensorMode::HighSpeed));
        assert_eq!(dec_4k.perf_raw.unwrap().mode_slice(), &[1]);

        let spec_4k = DeviceSpec {
            vid: VID_WLMOUSE,
            pid: 0xA887,
            default_name: "WLmouse Beast X 4K",
            brand: Brand::Wlmouse,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Wlmouse4k,
            default_sensor: SensorKind::Wlmouse26k,
        };
        let caps_4k = crate::protocol::write_capabilities(&spec_4k, &dec_4k);
        assert!(!caps_4k.writable);
        assert!(caps_4k.sensor_modes.is_empty());
        assert_eq!(
            caps_4k.sensor_mode_lock,
            Some(PerfLockReason::ReadOnlyProtocol)
        );
    }
}
