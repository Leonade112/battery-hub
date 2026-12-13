//! Nordic nRF54L15 / BITMOUSE 64-byte Report 0x08 protocol (`FF05:0001`, command `0x72`).
//!
//! Verified against `Fan4Metal/mouse_tray` (`nordic54.py`), `ferloom-wdbm` (`atk_zero.rs`),
//! and OpenMouse (`src/bitmouse/index.ts`, `src/drivers/atk/bitmouse-hid.ts`):
//! - Request (64B with Report ID `0x08`):
//!   `[0x08, checksum, 0x72, paramLen, 0x00, target, commandId, cmdLen, payload...]`
//!     - `checksum`: `sum(buf[2..64]) & 0xFF`.
//!     - `target`: `0x00` direct USB / dongle itself, `0x01` mouse behind 2.4G receiver.
//! - Reply (64B with Report ID `0x08`, no checksum byte):
//!   `[0x08, 0x72, status, cmdSn(0x3A), target, commandId, payloadLen, payload...]`
//!     - `status == 0x00` means fresh reply from mouse; `0xFF` / non-zero means asleep or error.
//!     - Tail bytes beyond `payloadLen` carry stale leftovers and MUST be sliced to `payloadLen`.

use std::thread;
use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidHandle, enumerate_hid};
use crate::protocol::{
    BatteryInfo, DriverInfo, PerfLockReason, PerfRawDiag, PlannedWrite, ProtocolError, RawFrame,
    SensorMode, WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep, collection_matches,
};
use crate::registry::{Brand, ConnectionMode, DeviceSpec};

const REPORT_ID: u8 = 0x08;
const FRAME_LEN: usize = 64;
const CMD_QUERY: u8 = 0x72;

// Verified BITMOUSE command IDs (`om_bitmouse_index.ts` `BITMOUSE_COMMAND`)
const CMD_SET_REPORT_RATE: u8 = 1;
const CMD_SET_DPI: u8 = 2;
const CMD_SET_SILENT_HEIGHT: u8 = 3;
const SUB_BATTERY: u8 = 7;
const SUB_CABLE_STATE: u8 = 8;
const CMD_GET_CONFIG: u8 = 9;
const CMD_SET_LINEAR_CORRECTION: u8 = 11;
const CMD_SET_RIPPLE_CONTROL: u8 = 12;
const CMD_SET_MOTION_SYNC: u8 = 13;
const CMD_GET_CHARGING_STATUS: u8 = 15;
const CMD_SET_SLEEP_TIME: u8 = 21;
const CMD_SET_DEBOUNCE: u8 = 22;
const CMD_GET_ADDRESS_DATA: u8 = 23;
const CMD_GET_DEVICE_TYPE: u8 = 26;
const CMD_GET_DEVICE_VERSION: u8 = 28;
const CMD_SET_SENSOR_MODEL: u8 = 31;
const CMD_MOUSE_CID_MID: u8 = 74;
const CMD_GET_DONGLE_VERSION: u8 = 136;

// Verified BITMOUSE single-byte address settings (`om_bitmouse_index.ts` `BITMOUSE_ADDRESS`)
const ADDR_SENSOR_MODEL: u16 = 74;

// Verified BITMOUSE DPI table layout (`cmd 23`, 7 chunks of 10 bytes from address 1)
const DPI_BLOCK_START_ADDR: u16 = 1;
const DPI_BLOCK_CHUNK_LEN: usize = 10;
const DPI_BLOCK_CHUNKS: usize = 7;
const DPI_STAGE_SLOTS: usize = 8;
const DPI_STAGE_BYTES: usize = 8;
const ADDRESS_DATA_HEADER: usize = 3;

pub const DPI_MIN: u32 = 10;
pub const DPI_MAX: u32 = 42_000;
const DEBOUNCE_MAX_MS: u8 = 15;
const SLEEP_MIN_SECS: u16 = 30;
const DEFAULT_STAGE_RGB: [(u8, u8, u8); 8] = [
    (255, 0, 0),
    (0, 0, 255),
    (0, 255, 0),
    (255, 255, 0),
    (255, 163, 0),
    (242, 10, 234),
    (0, 255, 255),
    (255, 255, 255),
];

/// Returns `true` only for verified ATK BITMOUSE (`nRF54L15`) PIDs so unknown custom sub-models
/// safely stay read-only.
pub const fn is_verified_bitmouse_pid(brand: Brand, pid: u16) -> bool {
    matches!(brand, Brand::Atk)
        && matches!(pid, 0x1154 | 0x1155 | 0x124F | 0x1304 | 0x1307 | 0x1308)
}

/// Computes the BITMOUSE additive checksum over bytes `[2..64]` (low 8 bits).
pub fn checksum(bytes_from_2: &[u8]) -> u8 {
    bytes_from_2.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

/// Builds a 64-byte BITMOUSE (`0x72`) command frame with dynamic checksum at byte 1.
pub fn build_cmd_frame(
    command_id: u8,
    param_len: u8,
    cmd_len: u8,
    target: u8,
    payload: &[u8],
) -> [u8; FRAME_LEN] {
    let mut buf = [0u8; FRAME_LEN];
    buf[0] = REPORT_ID;
    buf[2] = CMD_QUERY;
    buf[3] = param_len;
    buf[4] = 0x00;
    buf[5] = target;
    buf[6] = command_id;
    buf[7] = cmd_len;
    let copy_len = payload.len().min(FRAME_LEN - 8);
    buf[8..8 + copy_len].copy_from_slice(&payload[..copy_len]);
    buf[1] = checksum(&buf[2..]);
    buf
}

/// Builds a 64-byte Nordic nRF54L15 (`0x72`) single-byte query frame (battery / cable state).
pub fn build_request(sub_cmd: u8, wired: bool) -> [u8; FRAME_LEN] {
    build_cmd_frame(sub_cmd, 0x02, 0x01, u8::from(!wired), &[])
}

/// Aligns `dpi` to BITMOUSE PAW3950Ultra segmented hardware steps:
/// `10..=10000` (step 10), `10050..=30000` (step 50), `30100..=42000` (step 100).
pub fn align_dpi(dpi: u32) -> u32 {
    let clamped = dpi.clamp(DPI_MIN, DPI_MAX);
    if clamped <= 10_000 {
        ((clamped + 5) / 10 * 10).clamp(DPI_MIN, 10_000)
    } else if clamped <= 30_000 {
        if clamped < 10_025 {
            10_000
        } else {
            let offset = clamped - 10_050;
            (10_050 + ((offset + 25) / 50) * 50).min(30_000)
        }
    } else if clamped < 30_050 {
        30_000
    } else {
        let offset = clamped.saturating_sub(30_100);
        (30_100 + ((offset + 50) / 100) * 100).min(DPI_MAX)
    }
}

/// Steps `current` DPI across BITMOUSE's hardware bands (`10` / `50` / `100`).
pub fn step_dpi_by(current: u32, delta: i32) -> u32 {
    let cur = align_dpi(current);
    if delta == 0 {
        return cur;
    }
    let dir = delta.signum();
    let step = if dir > 0 {
        if cur < 10_000 {
            10
        } else if cur < 30_000 {
            50
        } else {
            100
        }
    } else if cur <= 10_000 {
        10
    } else if cur <= 30_000 {
        50
    } else {
        100
    };
    let next = if dir > 0 {
        cur.saturating_add(step).min(DPI_MAX)
    } else {
        cur.saturating_sub(step).max(DPI_MIN)
    };
    align_dpi(next)
}

pub fn decode_polling_rate(code: u8) -> Option<u16> {
    match code {
        0 => Some(1000),
        1 => Some(500),
        2 => Some(250),
        3 => Some(125),
        4 => Some(8000),
        5 => Some(4000),
        6 => Some(2000),
        _ => None,
    }
}

pub fn encode_polling_rate(hz: u16) -> Option<u8> {
    match hz {
        1000 => Some(0),
        500 => Some(1),
        250 => Some(2),
        125 => Some(3),
        8000 => Some(4),
        4000 => Some(5),
        2000 => Some(6),
        _ => None,
    }
}

/// Decodes BITMOUSE `address 74` (`sensorModel`) into `SensorMode`:
/// `0 = Basic/Eco (Standard)`, `4 = Athletics/High (Competitive)`, `5 = Athletics MAX 20K (Extreme)`.
pub const fn decode_sensor_mode(code: u8) -> Option<SensorMode> {
    match code {
        0 => Some(SensorMode::Standard),
        4 => Some(SensorMode::Competitive),
        5 => Some(SensorMode::Extreme),
        _ => None,
    }
}

/// Encodes `SensorMode` into BITMOUSE `cmd 31` (`setSensorModel`) byte code (`0 / 4 / 5`).
pub const fn encode_sensor_mode(mode: SensorMode) -> Option<u8> {
    match mode {
        SensorMode::Standard => Some(0),
        SensorMode::Competitive => Some(4),
        SensorMode::Extreme => Some(5),
        _ => None,
    }
}

fn decode_device_type_max_hz(code: u8) -> Option<u16> {
    match code {
        0 | 2 => Some(1000),
        4 | 6 => Some(2000),
        1 | 7 => Some(4000),
        3 | 5 => Some(8000),
        _ => None,
    }
}

/// Decoded BITMOUSE reply trimmed cleanly to `reported_len`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DecodedReply<'a> {
    status: u8,
    payload: &'a [u8],
}

fn decode_reply<'a>(frame: &'a [u8], expected_cmd: u8) -> Option<DecodedReply<'a>> {
    if frame.len() < 7 || frame[0] != REPORT_ID || frame[1] != CMD_QUERY || frame[5] != expected_cmd
    {
        return None;
    }
    let reported = usize::from(frame[6]);
    let avail = frame.len().saturating_sub(7);
    let len = reported.min(avail);
    Some(DecodedReply {
        status: frame[2],
        payload: &frame[7..7 + len],
    })
}

/// Parses a `0x72` single-byte reply for `sub_cmd` (battery / cable state).
/// Returns `Some(Ok((value, voltage_mv)))` on fresh reply, `Some(Err(()))` on asleep/error reply,
/// or `None` for unrelated/echo frames.
pub fn parse_reply(
    frame: &[u8],
    sub_cmd: u8,
    wired: bool,
) -> Option<Result<(u8, Option<u16>), ()>> {
    if frame.len() < 10
        || frame[0] != REPORT_ID
        || frame[1] != CMD_QUERY
        || frame[5] != sub_cmd
        || frame[6] != 0x01
    {
        return None;
    }
    if frame[2] != 0x00 {
        return Some(Err(()));
    }
    let voltage_mv = if wired && sub_cmd == SUB_BATTERY {
        let mv = u16::from_le_bytes([frame[8], frame[9]]);
        (2500..=5000).contains(&mv).then_some(mv)
    } else {
        None
    };
    Some(Ok((frame[7], voltage_mv)))
}

/// Decoded fields of `getCurrentMouseConfig` (`cmd 9`).
#[derive(Clone, Debug, PartialEq)]
pub struct BitmouseConfig {
    pub profile: u8,
    pub polling_rate_hz: Option<u16>,
    pub lod_mm: Option<f32>,
    pub motion_sync: Option<bool>,
    pub angle_snapping: Option<bool>,
    pub ripple_control: Option<bool>,
    pub sleep_secs: Option<u16>,
    pub debounce_ms: Option<u8>,
}

/// Decodes a trimmed `getCurrentMouseConfig` (`cmd 9`) payload.
pub fn decode_config(payload: &[u8]) -> Option<BitmouseConfig> {
    if payload.len() < 12 {
        return None;
    }
    let profile = if payload[0] == 0 { 1 } else { payload[0] };
    let polling_rate_hz = decode_polling_rate(payload[2]);
    let lod_code = payload[5].saturating_add(1);
    let lod_mm = (1..=11)
        .contains(&lod_code)
        .then(|| (f32::from(lod_code) + 6.0) / 10.0);
    let motion_sync = (payload[6] <= 1).then_some(payload[6] == 1);
    let angle_snapping = (payload[7] <= 1).then_some(payload[7] == 1);
    let ripple_control = (payload[8] <= 1).then_some(payload[8] == 1);
    let sleep_raw = u16::from_le_bytes([payload[9], payload[10]]);
    let sleep_secs = (sleep_raw >= 10).then_some(sleep_raw);
    let debounce_ms = (payload[11] <= 30).then_some(payload[11]);

    Some(BitmouseConfig {
        profile,
        polling_rate_hz,
        lod_mm,
        motion_sync,
        angle_snapping,
        ripple_control,
        sleep_secs,
        debounce_ms,
    })
}

/// One stored DPI stage entry in the 70-byte BITMOUSE DPI table (carrying RGB color).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitmouseDpiStage {
    pub x: u16,
    pub y: u16,
    pub blue: u8,
    pub green: u8,
    pub red: u8,
}

/// Decoded 70-byte BITMOUSE DPI table read via 7× `cmd 23` (`getAddressData`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmouseDpiBlock {
    pub current_index: u8,
    pub stage_count: u8,
    pub stages: Vec<BitmouseDpiStage>,
}

impl BitmouseDpiBlock {
    /// Leading contiguous stages with non-zero DPI (`om_bitmouse_index.ts` `bitmouseEnabledStages`).
    pub fn enabled_stages(&self) -> Vec<BitmouseDpiStage> {
        let limit = usize::from(if self.stage_count == 0 {
            self.stages.len() as u8
        } else {
            self.stage_count
        })
        .min(self.stages.len());
        let mut out = Vec::with_capacity(limit);
        for st in &self.stages[..limit] {
            if st.x == 0 {
                break;
            }
            out.push(*st);
        }
        out
    }

    fn from_driver_info(info: &DriverInfo) -> Self {
        let src = info
            .dpi_stages
            .as_deref()
            .unwrap_or(&[400, 800, 1600, 3200]);
        let count = src.len().clamp(1, DPI_STAGE_SLOTS);
        let mut stages = Vec::with_capacity(DPI_STAGE_SLOTS);
        for (i, &(r, g, b)) in DEFAULT_STAGE_RGB.iter().enumerate().take(DPI_STAGE_SLOTS) {
            let v = src
                .get(i)
                .copied()
                .map(|d| align_dpi(d) as u16)
                .unwrap_or(0);
            stages.push(BitmouseDpiStage {
                x: v,
                y: v,
                blue: b,
                green: g,
                red: r,
            });
        }
        let current_index = info
            .active_dpi_stage
            .unwrap_or(1)
            .saturating_sub(1)
            .min(count.saturating_sub(1) as u8);
        Self {
            current_index,
            stage_count: count as u8,
            stages,
        }
    }
}

/// Decodes the 66+ byte assembled BITMOUSE DPI table (`[currentIdx, stageCount, 8 × 8B]`).
pub fn decode_dpi_block(bytes: &[u8]) -> Option<BitmouseDpiBlock> {
    let needed = 2 + DPI_STAGE_SLOTS * DPI_STAGE_BYTES;
    if bytes.len() < needed {
        return None;
    }
    let mut stages = Vec::with_capacity(DPI_STAGE_SLOTS);
    for i in 0..DPI_STAGE_SLOTS {
        let at = 2 + i * DPI_STAGE_BYTES;
        stages.push(BitmouseDpiStage {
            x: u16::from_le_bytes([bytes[at], bytes[at + 1]]),
            y: u16::from_le_bytes([bytes[at + 2], bytes[at + 3]]),
            blue: bytes[at + 4],
            green: bytes[at + 5],
            red: bytes[at + 6],
        });
    }
    Some(BitmouseDpiBlock {
        current_index: bytes[0],
        stage_count: bytes[1],
        stages,
    })
}

fn exchange_cmd(
    dev: &HidHandle,
    command_id: u8,
    param_len: u8,
    cmd_len: u8,
    target: u8,
    payload: &[u8],
    timeout_ms: u64,
) -> Option<Vec<u8>> {
    let req = build_cmd_frame(command_id, param_len, cmd_len, target, payload);
    dev.transact(&req, timeout_ms, |frame| {
        let reply = decode_reply(frame, command_id)?;
        if reply.status == 0x00 {
            Some(reply.payload.to_vec())
        } else {
            None
        }
    })
    .ok()
}

fn read_address_byte(dev: &HidHandle, target: u8, addr: u16) -> Option<u8> {
    let payload = [(addr & 0xFF) as u8, ((addr >> 8) & 0xFF) as u8, 1];
    let reply = exchange_cmd(dev, CMD_GET_ADDRESS_DATA, 10, 13, target, &payload, 500)?;
    reply.get(ADDRESS_DATA_HEADER).copied()
}

fn read_dpi_block(dev: &HidHandle, target: u8) -> Option<BitmouseDpiBlock> {
    let mut raw = Vec::with_capacity(DPI_BLOCK_CHUNKS * DPI_BLOCK_CHUNK_LEN);
    for chunk_idx in 0..DPI_BLOCK_CHUNKS {
        let addr = DPI_BLOCK_START_ADDR + (chunk_idx * DPI_BLOCK_CHUNK_LEN) as u16;
        let payload = [
            (addr & 0xFF) as u8,
            ((addr >> 8) & 0xFF) as u8,
            DPI_BLOCK_CHUNK_LEN as u8,
        ];
        let reply = exchange_cmd(dev, CMD_GET_ADDRESS_DATA, 10, 13, target, &payload, 500)?;
        if reply.len() < ADDRESS_DATA_HEADER + DPI_BLOCK_CHUNK_LEN {
            return None;
        }
        raw.extend_from_slice(
            &reply[ADDRESS_DATA_HEADER..ADDRESS_DATA_HEADER + DPI_BLOCK_CHUNK_LEN],
        );
    }
    decode_dpi_block(&raw)
}

fn format_version(payload: &[u8]) -> Option<String> {
    if payload.len() < 3 {
        return None;
    }
    if payload[0] == 0 && payload[1] == 0 && payload[2] == 0 {
        return None;
    }
    Some(format!("v{}.{}.{}", payload[0], payload[1], payload[2]))
}

/// Lightweight battery + charging query for Nordic nRF54L15 64-byte devices.
pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;
    let wired = spec.connection == ConnectionMode::Wired;

    let req = build_request(SUB_BATTERY, wired);
    let (reply, raw_bat) = dev.transact(&req, 500, |frame| {
        parse_reply(frame, SUB_BATTERY, wired).map(|r| (r, RawFrame::from_slice(frame)))
    })?;

    let (percent, voltage_mv) = match reply {
        Ok((pct, mv)) if pct <= 100 => (pct, mv),
        Ok(_) => return Err(ProtocolError::InvalidReply("Nordic54 battery out of range")),
        Err(()) => {
            return Ok(BatteryInfo::offline(None, None, Some(raw_bat)));
        }
    };

    let charging = if wired {
        let chg_req = build_request(SUB_CABLE_STATE, true);
        match dev.transact(&chg_req, 350, |f| parse_reply(f, SUB_CABLE_STATE, true)) {
            Ok(Ok((state, _))) => Some(state == 0x02),
            _ => {
                // Fallback to BITMOUSE `getBatteryChargingStatus` (`cmd 15`, 1 = charging).
                match exchange_cmd(&dev, CMD_GET_CHARGING_STATUS, 2, 1, 0, &[], 350) {
                    Some(p) if !p.is_empty() => Some(p[0] == 1),
                    _ => Some(percent < 100),
                }
            }
        }
    } else {
        Some(false)
    };

    Ok(BatteryInfo {
        online: true,
        percent: Some(percent),
        voltage_percent: None,
        charging,
        voltage_mv,
        device_addr: None,
        detected_model: None,
        raw_battery: Some(raw_bat),
        raw_online: None,
    })
}

/// Full driver-parameter query for Nordic nRF54L15 / BITMOUSE devices:
/// reads `cmd 9` config block, 7× `cmd 23` DPI table (including original stage RGB colors),
/// `cmd 26` max polling rate, `cmd 28/136` firmware versions, and `cmd 74` CID/MID.
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;
    let wired = spec.connection == ConnectionMode::Wired;
    let target = u8::from(!wired);
    let mut info = DriverInfo::default();

    // 1. Read config block (`cmd 9`: polling rate, LOD, MotionSync, AngleSnap, Ripple, sleep, debounce).
    if let Some(cfg_payload) = exchange_cmd(&dev, CMD_GET_CONFIG, 19, 17, target, &[], 600)
        && let Some(cfg) = decode_config(&cfg_payload)
    {
        info.active_profile = Some(cfg.profile);
        info.polling_rate_hz = cfg.polling_rate_hz;
        info.lod_mm = cfg.lod_mm;
        info.motion_sync = cfg.motion_sync;
        info.angle_snapping = cfg.angle_snapping;
        info.ripple_control = cfg.ripple_control;
        info.sleep_secs = cfg.sleep_secs;
        info.debounce_ms = cfg.debounce_ms;
    }

    // 2. Read 70-byte DPI table via 7× `cmd 23` (`getAddressData`).
    if let Some(block) = read_dpi_block(&dev, target) {
        let usable = block.enabled_stages();
        if !usable.is_empty() {
            let stages: Vec<u32> = usable.iter().map(|s| u32::from(s.x)).collect();
            let active_idx = usize::from(block.current_index);
            if active_idx < stages.len() {
                info.active_dpi_stage = Some(block.current_index + 1);
                info.active_dpi = Some(stages[active_idx]);
            }
            info.dpi_stages = Some(stages);
        }
    }

    // 3. Read transport device type (`cmd 26`, target 0) for accurate max polling rate cap.
    if let Some(dt) = exchange_cmd(&dev, CMD_GET_DEVICE_TYPE, 2, 1, 0, &[], 350)
        && let Some(&code) = dt.first()
    {
        info.max_polling_rate_hz = decode_device_type_max_hz(code);
    }

    // 4. Read mouse firmware (`cmd 28`) and dongle firmware (`cmd 136` on target 0 when wireless).
    if let Some(mv) = exchange_cmd(&dev, CMD_GET_DEVICE_VERSION, 5, 3, target, &[], 350) {
        info.mouse_firmware = format_version(&mv);
    }
    if !wired && let Some(dv) = exchange_cmd(&dev, CMD_GET_DONGLE_VERSION, 5, 3, 0, &[], 350) {
        info.dongle_firmware = format_version(&dv);
    }

    // 5. Read CID/MID (`cmd 74`) to confirm model identity when available.
    if let Some(id_payload) = exchange_cmd(&dev, CMD_MOUSE_CID_MID, 8, 6, target, &[0], 350)
        && id_payload.len() >= 6
    {
        let cid = id_payload[1];
        let mid = u32::from_le_bytes([id_payload[2], id_payload[3], id_payload[4], id_payload[5]]);
        if mid <= u32::from(u8::MAX) {
            info.cid_mid = Some((cid, mid as u8));
            if cid == 1 && mid == 1 {
                info.detected_model = Some("ATK Zero");
            }
        }
    }

    // 6. Read sensor performance mode (`address 74`, 1 byte via `cmd 23`: 0=Basic, 4=Competitive, 5=Extreme 20K).
    if let Some(raw_mode) = read_address_byte(&dev, target, ADDR_SENSOR_MODEL) {
        let mut perf_raw = PerfRawDiag::default();
        perf_raw.set_mode("addr74", &[raw_mode]);
        info.perf_raw = Some(perf_raw);
        if let Some(mode) = decode_sensor_mode(raw_mode) {
            info.sensor_mode = Some(mode);
            info.turbo_20k = Some(mode == SensorMode::Extreme);
        }
    }

    Ok(info)
}

/// Computes verified writable capabilities for `Nordic54` (ATK BITMOUSE) devices.
/// Unverified/unknown sub-models or fields that failed to read back safely stay read-only.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if !is_verified_bitmouse_pid(spec.brand, spec.pid) {
        return WriteCaps {
            sensor_mode_lock: info.sensor_mode.map(|_| PerfLockReason::UnverifiedModel),
            turbo_20k_lock: info.turbo_20k.map(|_| PerfLockReason::UnverifiedModel),
            ..WriteCaps::default()
        };
    }
    if info.active_dpi.is_none() && info.polling_rate_hz.is_none() {
        return WriteCaps::default();
    }

    let fallback_cap = match spec.connection {
        ConnectionMode::Wired => 8000,
        ConnectionMode::Wireless => 8000,
    };
    let rate_cap = info
        .max_polling_rate_hz
        .unwrap_or(fallback_cap)
        .max(info.polling_rate_hz.unwrap_or(0));
    let polling_rates: Vec<u16> = [125u16, 250, 500, 1000, 2000, 4000, 8000]
        .into_iter()
        .filter(|&hz| hz <= rate_cap)
        .collect();

    WriteCaps {
        writable: true,
        can_edit_dpi: true,
        dpi_min: DPI_MIN,
        dpi_max: DPI_MAX,
        dpi_button_step: 10,
        dpi_fine_step: None,
        polling_rates: if info.polling_rate_hz.is_some() {
            polling_rates
        } else {
            Vec::new()
        },
        lod_tenths_mm: if info.lod_mm.is_some() {
            (7..=17).collect()
        } else {
            Vec::new()
        },
        sleep_secs: if info.sleep_secs.is_some() {
            vec![30, 60, 120, 300, 600, 1800]
        } else {
            Vec::new()
        },
        debounce_presets_ms: if info.debounce_ms.is_some() {
            vec![0, 2, 4, 6, 8, 12, 15]
        } else {
            Vec::new()
        },
        debounce_max_ms: DEBOUNCE_MAX_MS,
        can_motion_sync: info.motion_sync.is_some(),
        can_angle_snapping: info.angle_snapping.is_some(),
        can_ripple_control: info.ripple_control.is_some(),
        sensor_modes: if info.sensor_mode.is_some() {
            vec![
                SensorMode::Standard,
                SensorMode::Competitive,
                SensorMode::Extreme,
            ]
        } else {
            Vec::new()
        },
        sensor_mode_lock: None,
        can_turbo_20k: info.turbo_20k.is_some(),
        turbo_20k_lock: None,
        turbo_links_perf_mode: false,
        readonly_notice: None,
    }
}

fn plan_write_with_dpi_block(
    spec: &DeviceSpec,
    info: &DriverInfo,
    block_opt: Option<&BitmouseDpiBlock>,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if !is_verified_bitmouse_pid(spec.brand, spec.pid) {
        return Err(ProtocolError::Unsupported(
            "Nordic54 write disabled for unverified PID",
        ));
    }
    let target = u8::from(spec.connection == ConnectionMode::Wireless);

    match param {
        WriteParam::ActiveDpiStage(stage_1based) => {
            let block = block_opt
                .cloned()
                .unwrap_or_else(|| BitmouseDpiBlock::from_driver_info(info));
            let usable = block.enabled_stages();
            if stage_1based == 0 || usize::from(stage_1based) > usable.len() {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let idx = stage_1based - 1;
            let st = usable[usize::from(idx)];
            let payload = [
                idx,
                (st.x & 0xFF) as u8,
                (st.x >> 8) as u8,
                (st.y & 0xFF) as u8,
                (st.y >> 8) as u8,
                st.blue,
                st.green,
                st.red,
                0,
                1, // enable=1 moves the mouse onto this stage while preserving RGB
            ];
            let frame = build_cmd_frame(CMD_SET_DPI, 12, 10, target, &payload);
            Ok(PlannedWrite {
                summary: format!(
                    "Nordic54 DPI stage = {stage_1based} ({} DPI, RGB preserved) @ cmd 2",
                    st.x
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            let block = block_opt
                .cloned()
                .unwrap_or_else(|| BitmouseDpiBlock::from_driver_info(info));
            let usable = block.enabled_stages();
            if stage == 0 || usize::from(stage) > usable.len() {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let idx = stage - 1;
            let st = usable[usize::from(idx)];
            let aligned = align_dpi(dpi) as u16;
            let enable = u8::from(idx == block.current_index);
            let payload = [
                idx,
                (aligned & 0xFF) as u8,
                (aligned >> 8) as u8,
                (aligned & 0xFF) as u8,
                (aligned >> 8) as u8,
                st.blue,
                st.green,
                st.red,
                0,
                enable,
            ];
            let frame = build_cmd_frame(CMD_SET_DPI, 12, 10, target, &payload);
            Ok(PlannedWrite {
                summary: format!(
                    "Nordic54 DPI stage {stage} = {aligned} DPI (RGB preserved, enable={enable}) @ cmd 2"
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            let caps = write_capabilities(spec, info);
            if !caps.polling_rates.is_empty() && !caps.polling_rates.contains(&hz) {
                return Err(ProtocolError::InvalidParam(
                    "polling rate exceeds hardware limit",
                ));
            }
            let code = encode_polling_rate(hz)
                .ok_or(ProtocolError::InvalidParam("unsupported polling rate"))?;
            let frame = build_cmd_frame(CMD_SET_REPORT_RATE, 3, 1, target, &[code]);
            Ok(PlannedWrite {
                summary: format!("Nordic54 PollingRate = {hz} Hz (code {code}) @ cmd 1"),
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
            // OpenMouse `bitmouseSetLiftOffRequest(level)`: `[0, level - 1]` where level = tenths - 6.
            let offset_cal = tenths - 7;
            let frame = build_cmd_frame(CMD_SET_SILENT_HEIGHT, 4, 2, target, &[0, offset_cal]);
            Ok(PlannedWrite {
                summary: format!(
                    "Nordic54 LOD = {:.1} mm ([0, {offset_cal}]) @ cmd 3",
                    f32::from(tenths) / 10.0
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SleepSecs(secs) => {
            if secs < SLEEP_MIN_SECS {
                return Err(ProtocolError::InvalidParam(
                    "sleep timeout below 30s minimum",
                ));
            }
            let frame = build_cmd_frame(CMD_SET_SLEEP_TIME, 5, 2, target, &secs.to_le_bytes());
            Ok(PlannedWrite {
                summary: format!("Nordic54 Sleep = {secs}s @ cmd 21"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DebounceMs(ms) => {
            if ms > DEBOUNCE_MAX_MS {
                return Err(ProtocolError::InvalidParam("debounce exceeds 15 ms"));
            }
            let frame = build_cmd_frame(CMD_SET_DEBOUNCE, 3, 1, target, &[ms]);
            Ok(PlannedWrite {
                summary: format!("Nordic54 Debounce = {ms} ms @ cmd 22"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::MotionSync(enabled) => {
            let frame = build_cmd_frame(CMD_SET_MOTION_SYNC, 3, 1, target, &[u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!("Nordic54 MotionSync = {enabled} @ cmd 13"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::AngleSnapping(enabled) => {
            let frame = build_cmd_frame(
                CMD_SET_LINEAR_CORRECTION,
                3,
                1,
                target,
                &[u8::from(enabled)],
            );
            Ok(PlannedWrite {
                summary: format!("Nordic54 AngleSnapping = {enabled} @ cmd 11"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::RippleControl(enabled) => {
            let frame = build_cmd_frame(CMD_SET_RIPPLE_CONTROL, 3, 1, target, &[u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!("Nordic54 RippleControl = {enabled} @ cmd 12"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SensorMode(mode) => {
            if info.sensor_mode.is_none() {
                return Err(ProtocolError::Unsupported(
                    "sensor mode (address 74) not confirmed on this device",
                ));
            }
            let code = encode_sensor_mode(mode).ok_or(ProtocolError::InvalidParam(
                "Nordic54 supports only standard / competitive / extreme sensor modes",
            ))?;
            let frame = build_cmd_frame(CMD_SET_SENSOR_MODEL, 3, 1, target, &[code]);
            Ok(PlannedWrite {
                summary: format!(
                    "Nordic54 SensorMode = {} (code {code}) @ cmd 31",
                    mode.cli_name()
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::Turbo20k(enabled) => {
            if info.turbo_20k.is_none() {
                return Err(ProtocolError::Unsupported(
                    "20K sensor mode (address 74) not confirmed on this device",
                ));
            }
            let code = if enabled { 5u8 } else { 0u8 };
            let frame = build_cmd_frame(CMD_SET_SENSOR_MODEL, 3, 1, target, &[code]);
            Ok(PlannedWrite {
                summary: format!("Nordic54 20K Turbo = {enabled} (code {code}) @ cmd 31"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
    }
}

/// Builds the exact 64-byte `Nordic54` write frame without sending anything (`--set-dry-run`).
pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    plan_write_with_dpi_block(spec, info, None, param)
}

/// Checks whether a freshly read `DriverInfo` confirms the target `param` on `Nordic54`.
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
    let expected_cmd = req[6];

    // BITMOUSE writes often settle silently without an explicit ACK (`WRITE_SETTLE_MS = 120 ms`);
    // capture any optional reply within 180 ms and rely on post-write readback as truth.
    let res = dev.transact(req, 180, |frame| {
        let elapsed_ms = started.elapsed().as_millis() as u64;
        rx_frames.push((elapsed_ms, RawFrame::from_slice(frame)));
        let reply = decode_reply(frame, expected_cmd)?;
        (reply.status == 0x00).then_some(())
    });

    WriteTraceStep {
        tx: RawFrame::from_slice(req),
        rx_frames,
        ack_matched: res.is_ok(),
        attempts: 1,
    }
}

fn readback_after_write(
    coll: &HidCollection,
    spec: &DeviceSpec,
    needs_reconnect_delay: bool,
) -> Result<DriverInfo, ProtocolError> {
    let settle_ms = if needs_reconnect_delay { 220 } else { 120 };
    thread::sleep(Duration::from_millis(settle_ms));

    if needs_reconnect_delay {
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
    }

    match read_driver_info(coll, spec) {
        Ok(fresh) if fresh.polling_rate_hz.is_some() || fresh.active_dpi.is_some() => Ok(fresh),
        _ => {
            thread::sleep(Duration::from_millis(80));
            read_driver_info(coll, spec)
        }
    }
}

/// Executes a verified `Nordic54` write while preserving live stage RGB colors and confirming via readback.
pub fn write_param_with_trace(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    if !is_verified_bitmouse_pid(spec.brand, spec.pid) {
        return Err(ProtocolError::Unsupported(
            "Nordic54 write disabled for unverified PID",
        ));
    }
    let wired = spec.connection == ConnectionMode::Wired;
    let target = u8::from(!wired);

    let planned;
    let mut steps = Vec::new();
    let mut ack_error: Option<String> = None;

    {
        let dev = HidHandle::open_rw(coll)?;

        // 1. In wireless mode, verify mouse responds to lightweight battery query before writing.
        if !wired {
            let bat_req = build_request(SUB_BATTERY, false);
            let online = dev
                .transact(&bat_req, 450, |f| parse_reply(f, SUB_BATTERY, false))
                .ok()
                .is_some_and(|r| r.is_ok());
            if !online {
                return Err(ProtocolError::WriteFailed {
                    stage: "online",
                    detail: "mouse offline or sleeping",
                });
            }
        }

        // 2. For DPI writes, read live 70B DPI table (`cmd 23`) to preserve every stage's RGB color.
        let live_block = if matches!(
            param,
            WriteParam::ActiveDpiStage(_) | WriteParam::DpiStageValue { .. }
        ) {
            Some(
                read_dpi_block(&dev, target).ok_or(ProtocolError::WriteFailed {
                    stage: "online",
                    detail: "failed to read live BITMOUSE DPI table",
                })?,
            )
        } else {
            None
        };

        planned = plan_write_with_dpi_block(spec, info, live_block.as_ref(), param)?;

        for raw in &planned.frames {
            let mut frame = [0u8; FRAME_LEN];
            frame.copy_from_slice(&raw.as_slice()[..FRAME_LEN]);
            let step = send_write_frame_traced(&dev, &frame);
            if !step.ack_matched && ack_error.is_none() {
                ack_error = Some(format!(
                    "no immediate reply on cmd {} (confirming via readback)",
                    frame[6]
                ));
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

/// Executes a verified `Nordic54` write and confirms hardware state via live readback.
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
        return Err(ProtocolError::WriteFailed {
            stage: "mismatch",
            detail: "hardware readback did not match target",
        });
    }

    Err(ProtocolError::WriteFailed {
        stage: "readback",
        detail: "post-write readback failed",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{ProtocolKind, SensorKind};

    #[test]
    fn builds_and_parses_nordic54_battery() {
        let req = build_request(SUB_BATTERY, false);
        assert_eq!(&req[..8], &[0x08, 0x7D, 0x72, 0x02, 0x00, 0x01, 0x07, 0x01]);

        let req_wired = build_request(SUB_BATTERY, true);
        assert_eq!(
            &req_wired[..8],
            &[0x08, 0x7C, 0x72, 0x02, 0x00, 0x00, 0x07, 0x01]
        );

        let req_cable = build_request(SUB_CABLE_STATE, true);
        assert_eq!(
            &req_cable[..8],
            &[0x08, 0x7D, 0x72, 0x02, 0x00, 0x00, 0x08, 0x01]
        );

        let reply = [0x08, 0x72, 0x00, 0x3A, 0x00, 0x07, 0x01, 0x64, 0x16, 0x11];
        assert_eq!(
            parse_reply(&reply, SUB_BATTERY, true),
            Some(Ok((100, Some(4374))))
        );
        assert_eq!(
            parse_reply(&reply, SUB_BATTERY, false),
            Some(Ok((100, None)))
        );

        let asleep = [0x08, 0x72, 0x01, 0x3A, 0x00, 0x07, 0x01, 0x00, 0x00, 0x00];
        assert_eq!(parse_reply(&asleep, SUB_BATTERY, false), Some(Err(())));
    }

    #[test]
    fn decodes_bitmouse_config_dpi_block_and_plans_exact_write_frames() {
        // Config payload matching OpenMouse `bitmouseDecodeConfig`:
        // profile=1, ver=1, rate=6(2000Hz), offsetCal=3(1.0mm), MS=1, Angle=0, Ripple=1, sleep=60s, debounce=4ms
        let cfg_payload = [1u8, 1, 6, 0, 0, 3, 1, 0, 1, 60, 0, 4, 0, 0, 0, 0, 0];
        let cfg = decode_config(&cfg_payload).unwrap();
        assert_eq!(cfg.profile, 1);
        assert_eq!(cfg.polling_rate_hz, Some(2000));
        assert_eq!(cfg.lod_mm, Some(1.0));
        assert_eq!(cfg.motion_sync, Some(true));
        assert_eq!(cfg.angle_snapping, Some(false));
        assert_eq!(cfg.ripple_control, Some(true));
        assert_eq!(cfg.sleep_secs, Some(60));
        assert_eq!(cfg.debounce_ms, Some(4));

        // 70-byte DPI table with 3 enabled stages carrying custom BGR colors
        let mut raw = [0u8; 70];
        raw[0] = 1; // stage 2 active
        raw[1] = 8; // table size 8 (like ATK ZERO!)
        let stages = [
            (400u16, 0x11, 0x22, 0x33),
            (800, 0xAA, 0xBB, 0xCC),
            (1600, 0x44, 0x55, 0x66),
        ];
        for (i, (dpi, b, g, r)) in stages.into_iter().enumerate() {
            let at = 2 + i * 8;
            raw[at..at + 2].copy_from_slice(&dpi.to_le_bytes());
            raw[at + 2..at + 4].copy_from_slice(&dpi.to_le_bytes());
            raw[at + 4] = b;
            raw[at + 5] = g;
            raw[at + 6] = r;
        }
        let block = decode_dpi_block(&raw).unwrap();
        let enabled = block.enabled_stages();
        assert_eq!(enabled.len(), 3);
        assert_eq!(enabled[1].x, 800);
        assert_eq!(
            (enabled[1].blue, enabled[1].green, enabled[1].red),
            (0xAA, 0xBB, 0xCC)
        );

        let spec = DeviceSpec {
            vid: 0x373B,
            pid: 0x1155,
            default_name: "ATK Zero (8K Dongle-L1)",
            brand: Brand::Atk,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Nordic54,
            default_sensor: SensorKind::Native,
        };
        let info = DriverInfo {
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600]),
            polling_rate_hz: Some(2000),
            lod_mm: Some(1.0),
            sleep_secs: Some(60),
            debounce_ms: Some(4),
            motion_sync: Some(true),
            angle_snapping: Some(false),
            ripple_control: Some(true),
            max_polling_rate_hz: Some(8000),
            ..Default::default()
        };

        let caps = write_capabilities(&spec, &info);
        assert!(caps.writable);
        assert_eq!(
            (caps.dpi_min, caps.dpi_max, caps.dpi_button_step),
            (10, 42_000, 10)
        );
        assert_eq!(caps.dpi_fine_step, None);
        assert_eq!(caps.lod_tenths_mm.len(), 11);

        // DPI write preserves exact original stage BGR `(0xAA, 0xBB, 0xCC)` and sets enable=1 for active stage!
        let dpi_w = plan_write_with_dpi_block(
            &spec,
            &info,
            Some(&block),
            WriteParam::DpiStageValue { stage: 2, dpi: 810 },
        )
        .unwrap();
        let f = dpi_w.frames[0].as_slice();
        assert_eq!(f[0], 0x08);
        assert_eq!(f[1], checksum(&f[2..]));
        assert_eq!(&f[2..8], &[0x72, 12, 0x00, 0x01, CMD_SET_DPI, 10]);
        assert_eq!(
            &f[8..18],
            &[1, 0x2A, 0x03, 0x2A, 0x03, 0xAA, 0xBB, 0xCC, 0x00, 0x01]
        );

        // Switching active stage to stage 3 preserves stage 3's BGR `(0x44, 0x55, 0x66)` & sets enable=1
        let stg_w =
            plan_write_with_dpi_block(&spec, &info, Some(&block), WriteParam::ActiveDpiStage(3))
                .unwrap();
        let sf = stg_w.frames[0].as_slice();
        assert_eq!(
            &sf[8..18],
            &[2, 0x40, 0x06, 0x40, 0x06, 0x44, 0x55, 0x66, 0x00, 0x01]
        );

        // Polling 4000Hz (code 5), LOD 1.2mm ([0, 5]), Sleep 300s, Debounce 4ms, MS/Angle/Ripple
        let poll = plan_write(&spec, &info, WriteParam::PollingRateHz(4000)).unwrap();
        assert_eq!(&poll.frames[0].as_slice()[2..9], &[0x72, 3, 0, 1, 1, 1, 5]);
        let lod = plan_write(&spec, &info, WriteParam::LodTenthsMm(12)).unwrap();
        assert_eq!(
            &lod.frames[0].as_slice()[2..10],
            &[0x72, 4, 0, 1, 3, 2, 0, 5]
        );
        let slp = plan_write(&spec, &info, WriteParam::SleepSecs(300)).unwrap();
        assert_eq!(
            &slp.frames[0].as_slice()[2..10],
            &[0x72, 5, 0, 1, 21, 2, 0x2C, 0x01]
        );
        let deb = plan_write(&spec, &info, WriteParam::DebounceMs(4)).unwrap();
        assert_eq!(&deb.frames[0].as_slice()[2..9], &[0x72, 3, 0, 1, 22, 1, 4]);
        let ang = plan_write(&spec, &info, WriteParam::AngleSnapping(true)).unwrap();
        assert_eq!(&ang.frames[0].as_slice()[2..9], &[0x72, 3, 0, 1, 11, 1, 1]);

        // Segmented DPI alignment & stepping (10 / 50 / 100)
        assert_eq!(align_dpi(813), 810);
        assert_eq!(step_dpi_by(10_000, 10), 10_050);
        assert_eq!(step_dpi_by(10_050, -10), 10_000);
        assert_eq!(step_dpi_by(30_000, 10), 30_100);

        // Unverified custom Nordic54 PID stays safely read-only.
        let unknown = DeviceSpec {
            pid: 0x9999,
            ..spec
        };
        assert!(!write_capabilities(&unknown, &info).writable);
        assert!(plan_write(&unknown, &info, WriteParam::PollingRateHz(1000)).is_err());
    }

    #[test]
    fn sensor_mode_addr74_codec_cmd31_and_unverified_guard() {
        use crate::registry::{Brand, ConnectionMode, ProtocolKind, SensorKind};

        assert_eq!(decode_sensor_mode(0), Some(SensorMode::Standard));
        assert_eq!(decode_sensor_mode(4), Some(SensorMode::Competitive));
        assert_eq!(decode_sensor_mode(5), Some(SensorMode::Extreme));
        for bad in [1u8, 2, 3, 6, 0xFF] {
            assert_eq!(decode_sensor_mode(bad), None);
        }
        assert_eq!(encode_sensor_mode(SensorMode::Standard), Some(0));
        assert_eq!(encode_sensor_mode(SensorMode::Competitive), Some(4));
        assert_eq!(encode_sensor_mode(SensorMode::Extreme), Some(5));
        assert_eq!(encode_sensor_mode(SensorMode::LowPower), None);

        let spec = DeviceSpec {
            vid: 0x373B,
            pid: 0x1304,
            default_name: "ATK F1 V2",
            brand: Brand::Atk,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Nordic54,
            default_sensor: SensorKind::Native,
        };
        let info = DriverInfo {
            active_dpi: Some(800),
            polling_rate_hz: Some(1000),
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: Some(false),
            ..Default::default()
        };
        let caps = write_capabilities(&spec, &info);
        assert_eq!(
            caps.sensor_modes,
            vec![
                SensorMode::Standard,
                SensorMode::Competitive,
                SensorMode::Extreme
            ]
        );
        assert_eq!(caps.sensor_mode_lock, None);
        assert!(caps.can_turbo_20k);
        assert_eq!(caps.turbo_20k_lock, None);

        let plan = plan_write(&spec, &info, WriteParam::SensorMode(SensorMode::Extreme)).unwrap();
        let f = plan.frames[0].as_slice();
        assert_eq!(f[0], 0x08);
        assert_eq!(f[1], checksum(&f[2..]));
        assert_eq!(&f[2..9], &[0x72, 3, 0, 1, CMD_SET_SENSOR_MODEL, 1, 5]);
        // Turbo20k(true) maps cleanly to cmd 31 code 5 (Extreme 20K), false -> code 0 (Standard).
        let plan_20k_on = plan_write(&spec, &info, WriteParam::Turbo20k(true)).unwrap();
        assert_eq!(plan_20k_on.frames[0].as_slice(), f);
        let plan_20k_off = plan_write(&spec, &info, WriteParam::Turbo20k(false)).unwrap();
        assert_eq!(
            &plan_20k_off.frames[0].as_slice()[2..9],
            &[0x72, 3, 0, 1, CMD_SET_SENSOR_MODEL, 1, 0]
        );

        // Unverified PID degrades cleanly to read-only with UnverifiedModel lock reason.
        let unknown = DeviceSpec {
            pid: 0x9999,
            ..spec
        };
        let unv_caps = write_capabilities(&unknown, &info);
        assert!(!unv_caps.writable);
        assert!(unv_caps.sensor_modes.is_empty());
        assert!(!unv_caps.can_turbo_20k);
        assert_eq!(
            unv_caps.sensor_mode_lock,
            Some(PerfLockReason::UnverifiedModel)
        );
        assert_eq!(
            unv_caps.turbo_20k_lock,
            Some(PerfLockReason::UnverifiedModel)
        );
        assert!(plan_write(&unknown, &info, WriteParam::SensorMode(SensorMode::Extreme)).is_err());
        assert!(plan_write(&unknown, &info, WriteParam::Turbo20k(true)).is_err());
    }
}
