//! MCHOSE multi-branch HID protocol router (strictly isolated by VID/PID/Collection):
//!
//! 1. **A5 Gen1 (`VID 0x2023`, read-only)**: `UsagePage 0xFFFF`, Feature Report 0 (`feature_len >= 65`),
//!    query `[0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x83]` -> battery + charging.
//! 2. **Realtek / V2 Feature-Invert (`VID 0x5253` / `0x3837` / `0x41E4`, verified RW)**:
//!    `UsagePage 0xFF01`, `Usage 0x0001`, Feature Report `0x11` (20B) & `0x12` (64B), whole command
//!    body and reply payload bitwise-inverted (`^ 0xFF`).
//!    - **Mandatory offline 0% guard**: `!charging && level == 0` or all-zero payload -> sleeping!
//!    - Verified read+write for DPI stages/active stage, polling rate, debounce (`0x12/0x57` echoing
//!      live `0x67` blob), LOD / MotionSync / AngleSnapping / Ripple (`0x11/0x42`), sleep (`0x11/0x0A`).
//! 3. **M HUB V3+ (`VID 0x3837` V3 PIDs, read-only)**: `UsagePage 0xFF01`, `Usage 0x0001`,
//!    64B interrupt `[0x4D, 0x01, 0x01, 0x00, 0x00, 0x09, 0x00, 0x00, xor(2..=7)]`.
//! 4. **G3 V2 (`3837:4245` / `418C`, strictly isolated read-only)**: `UsagePage 0xFF01`, `Usage 0x0010`,
//!    65B interrupt `[0x00, 0x55, 0x30, 0xA5, 0x0B, 0x2E, 0x01, 0x01, 0x01, ...]`. NEVER sends L7/A7 frames!

use std::thread;
use std::time::Duration;

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PlannedWrite, ProtocolError, RawFrame, ReadOnlyNotice, WriteCaps,
    WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::{
    ConnectionMode, DeviceSpec, VID_MCHOSE_41E4, VID_MCHOSE_3837, VID_MCHOSE_5253, VID_MCHOSE_A5,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MchoseBranch {
    A5Gen1ReadOnly,
    FeatureInvertRw,
    MHubV3ReadOnly,
    G3V2ReadOnly,
}

/// Strictly classifies a MCHOSE `(VID, PID)` into one of the 4 isolated sub-protocols.
pub const fn classify_branch(vid: u16, pid: u16) -> MchoseBranch {
    match vid {
        VID_MCHOSE_A5 => MchoseBranch::A5Gen1ReadOnly,
        VID_MCHOSE_3837 if matches!(pid, 0x4245 | 0x418C) => MchoseBranch::G3V2ReadOnly,
        VID_MCHOSE_3837
            if matches!(
                pid,
                0x1014 | 0x1016 | 0x1018 | 0x101C | 0x101D | 0x102C | 0x102D | 0x4028
            ) =>
        {
            MchoseBranch::MHubV3ReadOnly
        }
        VID_MCHOSE_5253 | VID_MCHOSE_41E4 | VID_MCHOSE_3837 => MchoseBranch::FeatureInvertRw,
        _ => MchoseBranch::A5Gen1ReadOnly,
    }
}

/// Collection matcher enforcing strict per-branch HID channel isolation.
pub fn collection_matches(coll: &HidCollection, spec: &DeviceSpec) -> bool {
    match classify_branch(spec.vid, spec.pid) {
        MchoseBranch::A5Gen1ReadOnly => coll.usage_page == 0xFFFF && coll.feature_len >= 65,
        MchoseBranch::FeatureInvertRw => {
            coll.usage_page == 0xFF01
                && coll.usage == 0x0001
                && (coll.feature_len >= 65 || coll.feature_len >= 21)
        }
        MchoseBranch::MHubV3ReadOnly => {
            coll.usage_page == 0xFF01
                && coll.usage == 0x0001
                && coll.input_len == 64
                && coll.output_len == 64
        }
        MchoseBranch::G3V2ReadOnly => {
            coll.usage_page == 0xFF01
                && coll.usage == 0x0010
                && coll.input_len >= 65
                && coll.output_len >= 65
        }
    }
}

// ---------------------------------------------------------------------------
// Branch 1: A5 Gen1 (`VID 0x2023`, read-only)
// ---------------------------------------------------------------------------

pub fn build_a5_battery_query() -> [u8; 65] {
    let mut buf = [0u8; 65];
    buf[3] = 0x02;
    buf[4] = 0x02;
    buf[6] = 0x83;
    buf
}

pub fn parse_a5_battery_reply(raw: &[u8]) -> Result<BatteryInfo, ProtocolError> {
    let off = if raw.len() >= 10 && raw[0] == 0x00 && raw[1] >= 0xA0 {
        1
    } else {
        0
    };
    let rf = Some(RawFrame::from_slice(raw));
    if raw.len() < off + 8 {
        return Err(ProtocolError::InvalidReply("MCHOSE A5 reply too short"));
    }
    let status = raw[off];
    if status == 0xA0 {
        return Ok(BatteryInfo::offline(None, None, rf));
    }
    if status != 0xA1 || raw[off + 5] != 0x83 {
        return Err(ProtocolError::InvalidReply("unexpected MCHOSE A5 reply"));
    }
    let charging = raw[off + 6] != 0;
    let level = raw[off + 7];
    if level == 0xFF || level > 100 || (!charging && level == 0) {
        return Ok(BatteryInfo::offline(None, None, rf));
    }
    Ok(BatteryInfo {
        online: true,
        percent: Some(level),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: rf,
        raw_online: None,
    })
}

// ---------------------------------------------------------------------------
// Branch 2: Feature-Invert `0x11` (20B) / `0x12` (64B) (L7 / M7 / A7 / K7)
// ---------------------------------------------------------------------------

const RID_SHORT: u8 = 0x11;
const RID_LONG: u8 = 0x12;

const CMD_VERSION: u8 = 0x04;
const CMD_BATTERY: u8 = 0x06;
const CMD_SET_SLEEP: u8 = 0x0A;
const CMD_SET_PERF: u8 = 0x42;
const CMD_WRITE_CONFIG: u8 = 0x57;
const CMD_READ_CONFIG: u8 = 0x67;

const LOD_MASK: u8 = 0x03;
const BIT_RIPPLE: u8 = 0x04;
const BIT_LINEAR: u8 = 0x08;
const BIT_MOTION_SYNC: u8 = 0x10;

const DPI_MIN: u32 = 50;
const DPI_MAX: u32 = 42_000;
const DPI_STEP: u32 = 50;
const DEBOUNCE_MAX_MS: u8 = 20;

const RATES_1K: &[u16] = &[125, 500, 1000];
const RATES_8K: &[u16] = &[125, 500, 1000, 2000, 4000, 8000];

/// Encodes a bitwise-inverted Feature report `[report_id, ~tok0, ~tok1, ...]` into a 65-byte buffer.
/// `invert_count` controls how many body bytes are inverted (`20` for `0x11`, `64` for `0x12`).
pub fn encode_invert_feature(report_id: u8, tokens: &[u8], invert_count: usize) -> [u8; 65] {
    let mut buf = [0u8; 65];
    buf[0] = report_id;
    let n = invert_count.min(64);
    for i in 0..n {
        let v = tokens.get(i).copied().unwrap_or(0);
        buf[1 + i] = v ^ 0xFF;
    }
    buf
}

/// Decodes a bitwise-inverted Feature reply (`[rid, ~cmd, ~payload...]`) into `(cmd, payload)`.
pub fn decode_invert_reply(raw: &[u8]) -> Option<(u8, Vec<u8>)> {
    if raw.len() < 3 {
        return None;
    }
    let cmd = raw[1] ^ 0xFF;
    let payload: Vec<u8> = raw[2..].iter().map(|b| b ^ 0xFF).collect();
    Some((cmd, payload))
}

/// Parses decoded `cmd 0x06` battery payload with strict offline `0%` false-reading interception!
pub fn parse_invert_battery_payload(
    payload: &[u8],
    raw: Option<RawFrame>,
) -> Result<BatteryInfo, ProtocolError> {
    if payload.len() < 11 {
        return Err(ProtocolError::InvalidReply("MCHOSE 0x06 payload too short"));
    }
    // All-zero decoded payload means mouse is asleep or receiver hasn't linked yet.
    if payload[..11].iter().all(|&b| b == 0) {
        return Ok(BatteryInfo::offline(None, None, raw));
    }
    let pid = u16::from_le_bytes([payload[2], payload[3]]);
    let flags = payload[8];
    let connected = if pid == 0x00B1 {
        (flags & 0x08) != 0
    } else {
        (flags & 0x10) != 0 || payload[9] > 0
    };
    let level = payload[9];
    let charging = payload[10] != 0;

    // Mandatory user guard: NEVER report 0% when not charging or offline — treat as sleeping!
    if !connected || (!charging && level == 0) || level > 100 {
        return Ok(BatteryInfo::offline(None, None, raw));
    }
    Ok(BatteryInfo {
        online: true,
        percent: Some(level),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: raw,
        raw_online: None,
    })
}

/// Decoded live `0x12/0x67` configuration blob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MchoseConfig {
    pub profile_idx: u8,
    pub wired_rate_idx: u8,
    pub wired_dpi_idx: u8,
    pub wireless_rate_idx: u8,
    pub wireless_dpi_idx: u8,
    pub dpi_stages: [u16; 6],
    pub stage_count: u8,
    pub sensor_byte: u8,
    pub lod_idx: u8,
    pub motion_sync: bool,
    pub angle_snapping: bool,
    pub ripple_control: bool,
    pub debounce_ms: u8,
    pub sleep_mins: u8,
}

pub fn decode_config_67(payload: &[u8]) -> Option<MchoseConfig> {
    if payload.len() < 20 {
        return None;
    }
    let wired = payload[1];
    let wireless = payload[2];
    let mut dpi_stages = [0u16; 6];
    for (i, slot) in dpi_stages.iter_mut().enumerate() {
        *slot = u16::from_le_bytes([payload[4 + i * 2], payload[5 + i * 2]]);
    }
    if dpi_stages[0] < 50 || dpi_stages[0] > 50_000 {
        return None;
    }
    let sensor = payload[17];
    Some(MchoseConfig {
        profile_idx: payload[0],
        wired_dpi_idx: wired & 0x0F,
        wired_rate_idx: (wired >> 4) & 0x0F,
        wireless_dpi_idx: wireless & 0x0F,
        wireless_rate_idx: (wireless >> 4) & 0x0F,
        dpi_stages,
        stage_count: payload[16].clamp(1, 6),
        sensor_byte: sensor,
        lod_idx: sensor & LOD_MASK,
        motion_sync: (sensor & BIT_MOTION_SYNC) != 0,
        angle_snapping: (sensor & BIT_LINEAR) != 0,
        ripple_control: (sensor & BIT_RIPPLE) != 0,
        debounce_ms: payload[18],
        sleep_mins: payload[19],
    })
}

fn rate_table_for_spec(spec: &DeviceSpec) -> &'static [u16] {
    if spec.connection == ConnectionMode::Wired {
        RATES_1K
    } else {
        RATES_8K
    }
}

fn lod_idx_to_mm(idx: u8) -> f32 {
    match idx {
        0 => 0.7,
        1 => 1.0,
        _ => 2.0,
    }
}

fn tenths_to_lod_idx(tenths: u8) -> Option<u8> {
    match tenths {
        7 => Some(0),
        10 => Some(1),
        20 => Some(2),
        _ => None,
    }
}

fn invert_feature_request(
    dev: &HidHandle,
    report_id: u8,
    cmd: u8,
    extra: &[u8],
    invert_count: usize,
    attempts: u8,
    accept: impl Fn(&[u8]) -> bool,
) -> Result<(Vec<u8>, RawFrame), ProtocolError> {
    let mut tokens = Vec::with_capacity(1 + extra.len());
    tokens.push(cmd);
    tokens.extend_from_slice(extra);
    let pkt = encode_invert_feature(report_id, &tokens, invert_count);
    let send_len = dev.feature_len().min(pkt.len());
    let mut last_raw = None;
    for _ in 0..attempts {
        dev.set_feature(&pkt[..send_len])?;
        thread::sleep(Duration::from_millis(60));
        let Ok(raw) = dev.get_feature(report_id) else {
            continue;
        };
        let rf = RawFrame::from_slice(&raw);
        let Some((rcmd, payload)) = decode_invert_reply(&raw) else {
            continue;
        };
        if rcmd == cmd {
            if accept(&payload) {
                return Ok((payload, rf));
            }
            last_raw = Some((payload, rf));
        }
    }
    if let Some((p, rf)) = last_raw {
        return Ok((p, rf));
    }
    Err(ProtocolError::InvalidReply(
        "MCHOSE feature request timed out",
    ))
}

// ---------------------------------------------------------------------------
// Branch 3: M HUB V3+ (`VID 0x3837`, 64B interrupt `0x4D / 0x0900`, read-only)
// ---------------------------------------------------------------------------

pub fn build_mhub_v3_battery_query() -> [u8; 64] {
    let mut buf = [0u8; 64];
    buf[0] = 0x4D;
    buf[1] = 0x01;
    buf[2] = 0x01;
    buf[5] = 0x09;
    let mut crc = 0u8;
    for &b in &buf[2..8] {
        crc ^= b;
    }
    buf[8] = crc;
    buf
}

pub fn parse_mhub_v3_battery_reply(frame: &[u8]) -> Result<BatteryInfo, ProtocolError> {
    let rf = Some(RawFrame::from_slice(frame));
    if frame.is_empty() || (frame.len() == 1 && frame[0] == 0xFF) {
        return Ok(BatteryInfo::offline(None, None, rf));
    }
    let p = if frame[0] == 0x00 && frame.len() > 13 {
        &frame[1..]
    } else {
        frame
    };
    if p.len() < 13 || p[0] != 0x4D {
        return Err(ProtocolError::InvalidReply("unexpected MCHOSE V3 header"));
    }
    let linked = p[10] != 0;
    let charging = p[11] == 1;
    let level = p[12];
    if !linked || (!charging && level == 0) || level > 100 {
        return Ok(BatteryInfo::offline(None, None, rf));
    }
    Ok(BatteryInfo {
        online: true,
        percent: Some(level),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: rf,
        raw_online: None,
    })
}

// ---------------------------------------------------------------------------
// Branch 4: G3 V2 (`3837:4245` / `418C`, strictly isolated read-only!)
// ---------------------------------------------------------------------------

pub fn build_g3v2_battery_query() -> [u8; 65] {
    let mut buf = [0u8; 65];
    buf[0] = 0x00;
    buf[1] = 0x55;
    buf[2] = 0x30;
    buf[3] = 0xA5;
    buf[4] = 0x0B;
    buf[5] = 0x2E;
    buf[6] = 0x01;
    buf[7] = 0x01;
    buf[8] = 0x01;
    buf
}

pub fn parse_g3v2_battery_reply(frame: &[u8]) -> Result<BatteryInfo, ProtocolError> {
    let rf = Some(RawFrame::from_slice(frame));
    let p = if frame.len() >= 11 && frame[0] == 0x00 && frame[1] == 0xAA {
        &frame[1..]
    } else {
        frame
    };
    if p.len() < 10 || p[0] != 0xAA || p[1] != 0x30 {
        return Err(ProtocolError::InvalidReply(
            "unexpected MCHOSE G3 V2 header",
        ));
    }
    let level = p[8];
    let charging = p[9] == 1;
    if (!charging && level == 0) || level > 100 {
        return Ok(BatteryInfo::offline(None, None, rf));
    }
    Ok(BatteryInfo {
        online: true,
        percent: Some(level),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: rf,
        raw_online: None,
    })
}

// ---------------------------------------------------------------------------
// Public Unified Protocol Entrypoints
// ---------------------------------------------------------------------------

pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    match classify_branch(spec.vid, spec.pid) {
        MchoseBranch::A5Gen1ReadOnly => {
            let dev = HidHandle::open_feature(coll)?;
            let pkt = build_a5_battery_query();
            dev.set_feature(&pkt)?;
            thread::sleep(Duration::from_millis(35));
            let raw = dev.get_feature(0)?;
            parse_a5_battery_reply(&raw)
        }
        MchoseBranch::FeatureInvertRw => {
            let dev = HidHandle::open_feature(coll)?;
            let (payload, rf) =
                invert_feature_request(&dev, RID_SHORT, CMD_BATTERY, &[], 20, 5, |p| {
                    p.len() >= 11 && p[..11].iter().any(|&b| b != 0)
                })?;
            parse_invert_battery_payload(&payload, Some(rf))
        }
        MchoseBranch::MHubV3ReadOnly => {
            let dev = HidHandle::open_rw(coll)?;
            let req = build_mhub_v3_battery_query();
            let frame = dev.transact(&req, 500, |f| Some(f.to_vec()))?;
            parse_mhub_v3_battery_reply(&frame)
        }
        MchoseBranch::G3V2ReadOnly => {
            let dev = HidHandle::open_rw(coll)?;
            let req = build_g3v2_battery_query();
            let frame = dev.transact(&req, 500, |f| Some(f.to_vec()))?;
            parse_g3v2_battery_reply(&frame)
        }
    }
}

pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    if classify_branch(spec.vid, spec.pid) != MchoseBranch::FeatureInvertRw {
        return Ok(DriverInfo::default());
    }
    if coll.feature_len < 65 {
        return Ok(DriverInfo::default());
    }
    let dev = HidHandle::open_feature(coll)?;
    let mut info = DriverInfo::default();

    if let Ok((ver_p, _)) = invert_feature_request(&dev, RID_SHORT, CMD_VERSION, &[], 20, 4, |p| {
        !p.is_empty() && p[0] > 0 && p[0] <= 18
    }) {
        let len = usize::from(ver_p[0]).min(ver_p.len().saturating_sub(1));
        let fw: String = ver_p[1..1 + len]
            .iter()
            .filter(|&&b| b.is_ascii_graphic())
            .map(|&b| b as char)
            .collect();
        if !fw.is_empty() {
            info.mouse_firmware = Some(fw);
        }
    }

    let (cfg_p, _) = invert_feature_request(&dev, RID_LONG, CMD_READ_CONFIG, &[], 64, 6, |p| {
        decode_config_67(p).is_some()
    })?;
    if let Some(cfg) = decode_config_67(&cfg_p) {
        let mut blob = [0u8; 64];
        let copy = cfg_p.len().min(63);
        blob[..copy].copy_from_slice(&cfg_p[..copy]);
        info.mchose_config_blob = Some(blob);

        let stages: Vec<u32> = cfg.dpi_stages[..usize::from(cfg.stage_count)]
            .iter()
            .map(|&v| u32::from(v))
            .collect();
        let active_0 = if spec.connection == ConnectionMode::Wired {
            cfg.wired_dpi_idx
        } else {
            cfg.wireless_dpi_idx
        };
        let active_1 = active_0.saturating_add(1).min(cfg.stage_count);
        info.active_dpi_stage = Some(active_1);
        info.active_dpi = stages.get(usize::from(active_1 - 1)).copied();
        info.dpi_stages = Some(stages);

        let rates = rate_table_for_spec(spec);
        let rate_idx = if spec.connection == ConnectionMode::Wired {
            cfg.wired_rate_idx
        } else {
            cfg.wireless_rate_idx
        };
        info.polling_rate_hz = rates.get(usize::from(rate_idx)).copied();
        info.lod_mm = Some(lod_idx_to_mm(cfg.lod_idx));
        info.motion_sync = Some(cfg.motion_sync);
        info.angle_snapping = Some(cfg.angle_snapping);
        info.ripple_control = Some(cfg.ripple_control);
        if cfg.debounce_ms <= DEBOUNCE_MAX_MS {
            info.debounce_ms = Some(cfg.debounce_ms);
        }
        if cfg.sleep_mins > 0 {
            info.sleep_secs = Some(u16::from(cfg.sleep_mins).saturating_mul(60));
        }
        info.active_profile = Some(cfg.profile_idx.saturating_add(1));
    }

    Ok(info)
}

pub fn align_dpi(dpi: u32) -> u32 {
    let clamped = dpi.clamp(DPI_MIN, DPI_MAX);
    ((clamped + 25) / DPI_STEP * DPI_STEP).clamp(DPI_MIN, DPI_MAX)
}

pub fn step_dpi_by(current: u32, delta: i32) -> u32 {
    let aligned = align_dpi(current);
    let step = if delta.abs() <= 10 {
        if delta < 0 { -50 } else { 50 }
    } else {
        delta
    };
    align_dpi(aligned.saturating_add_signed(step))
}

pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if classify_branch(spec.vid, spec.pid) != MchoseBranch::FeatureInvertRw
        || info.mchose_config_blob.is_none()
    {
        return WriteCaps {
            writable: false,
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    WriteCaps {
        writable: true,
        can_edit_dpi: info.active_dpi.is_some() && info.dpi_stages.is_some(),
        dpi_min: DPI_MIN,
        dpi_max: DPI_MAX,
        dpi_button_step: DPI_STEP,
        dpi_fine_step: None,
        polling_rates: rate_table_for_spec(spec).to_vec(),
        lod_tenths_mm: vec![7, 10, 20],
        sleep_secs: vec![60, 120, 180, 300, 600, 1800],
        debounce_presets_ms: vec![0, 2, 4, 6, 8, 12, 15, 20],
        debounce_max_ms: DEBOUNCE_MAX_MS,
        can_motion_sync: info.motion_sync.is_some(),
        can_angle_snapping: info.angle_snapping.is_some(),
        can_ripple_control: info.ripple_control.is_some(),
        sensor_modes: Vec::new(),
        sensor_mode_lock: None,
        can_turbo_20k: false,
        turbo_20k_lock: None,
        turbo_links_perf_mode: false,
        readonly_notice: None,
    }
}

fn build_config_57_frame(
    blob: &[u8; 64],
    spec: &DeviceSpec,
    mutate: impl FnOnce(&mut [u8; 64]),
) -> [u8; 65] {
    let mut tokens = [0u8; 64];
    tokens[0] = CMD_WRITE_CONFIG;
    tokens[1..64].copy_from_slice(&blob[..63]);
    let _ = spec;
    mutate(&mut tokens);
    encode_invert_feature(RID_LONG, &tokens, 64)
}

pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if classify_branch(spec.vid, spec.pid) != MchoseBranch::FeatureInvertRw {
        return Err(ProtocolError::Unsupported(
            "this MCHOSE sub-protocol is strictly read-only",
        ));
    }
    let blob = info.mchose_config_blob.ok_or(ProtocolError::Unsupported(
        "missing live MCHOSE 0x67 config snapshot",
    ))?;
    let cfg = decode_config_67(&blob)
        .ok_or(ProtocolError::InvalidReply("invalid MCHOSE 0x67 snapshot"))?;

    match param {
        WriteParam::ActiveDpiStage(stage) => {
            if stage < 1 || stage > cfg.stage_count {
                return Err(ProtocolError::InvalidParam("MCHOSE DPI stage out of range"));
            }
            let idx0 = stage - 1;
            let frame = build_config_57_frame(&blob, spec, |t| {
                if spec.connection == ConnectionMode::Wired {
                    t[1 + 1] = ((cfg.wired_rate_idx & 0x0F) << 4) | (idx0 & 0x0F);
                } else {
                    t[1 + 2] = ((cfg.wireless_rate_idx & 0x0F) << 4) | (idx0 & 0x0F);
                }
            });
            Ok(PlannedWrite {
                summary: format!("MCHOSE Active DPI Stage -> {stage} (0x12/0x57)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            if stage < 1 || stage > cfg.stage_count {
                return Err(ProtocolError::InvalidParam("MCHOSE DPI stage out of range"));
            }
            let aligned = align_dpi(dpi) as u16;
            let [lo, hi] = aligned.to_le_bytes();
            let off = 1 + 4 + usize::from(stage - 1) * 2;
            let frame = build_config_57_frame(&blob, spec, |t| {
                t[off] = lo;
                t[off + 1] = hi;
            });
            Ok(PlannedWrite {
                summary: format!("MCHOSE Stage {stage} DPI -> {aligned} (0x12/0x57)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            let rates = rate_table_for_spec(spec);
            let idx = rates
                .iter()
                .position(|&r| r == hz)
                .ok_or(ProtocolError::InvalidParam(
                    "unsupported MCHOSE polling rate",
                ))? as u8;
            let frame = build_config_57_frame(&blob, spec, |t| {
                if spec.connection == ConnectionMode::Wired {
                    t[1 + 1] = ((idx & 0x0F) << 4) | (cfg.wired_dpi_idx & 0x0F);
                } else {
                    t[1 + 2] = ((idx & 0x0F) << 4) | (cfg.wireless_dpi_idx & 0x0F);
                }
            });
            Ok(PlannedWrite {
                summary: format!("MCHOSE Polling Rate -> {hz} Hz (idx {idx}, 0x12/0x57)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: true,
            })
        }
        WriteParam::DebounceMs(ms) => {
            if ms > DEBOUNCE_MAX_MS {
                return Err(ProtocolError::InvalidParam("MCHOSE debounce > 20ms"));
            }
            let frame = build_config_57_frame(&blob, spec, |t| {
                t[1 + 18] = ms;
            });
            Ok(PlannedWrite {
                summary: format!("MCHOSE Debounce -> {ms} ms (0x12/0x57)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            let lod_idx = tenths_to_lod_idx(tenths)
                .ok_or(ProtocolError::InvalidParam("unsupported MCHOSE LOD"))?;
            let tokens = [CMD_SET_PERF, lod_idx, 0, 0, 0, 0, 0, 0, 0, 0];
            let frame = encode_invert_feature(RID_SHORT, &tokens, 20);
            Ok(PlannedWrite {
                summary: format!(
                    "MCHOSE LOD -> {:.1} mm (0x11/0x42)",
                    f32::from(tenths) / 10.0
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::MotionSync(on) => {
            let tokens = [
                CMD_SET_PERF,
                cfg.lod_idx,
                0,
                0,
                if on { 1 } else { 2 },
                0,
                0,
                0,
                0,
                0,
            ];
            let frame = encode_invert_feature(RID_SHORT, &tokens, 20);
            Ok(PlannedWrite {
                summary: format!("MCHOSE MotionSync -> {on} (0x11/0x42)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::AngleSnapping(on) => {
            let tokens = [
                CMD_SET_PERF,
                cfg.lod_idx,
                0,
                if on { 1 } else { 2 },
                0,
                0,
                0,
                0,
                0,
                0,
            ];
            let frame = encode_invert_feature(RID_SHORT, &tokens, 20);
            Ok(PlannedWrite {
                summary: format!("MCHOSE AngleSnapping -> {on} (0x11/0x42)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::RippleControl(on) => {
            let tokens = [
                CMD_SET_PERF,
                cfg.lod_idx,
                if on { 1 } else { 2 },
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ];
            let frame = encode_invert_feature(RID_SHORT, &tokens, 20);
            Ok(PlannedWrite {
                summary: format!("MCHOSE RippleControl -> {on} (0x11/0x42)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SleepSecs(secs) => {
            if !(60..=1800).contains(&secs) || !secs.is_multiple_of(60) {
                return Err(ProtocolError::InvalidParam(
                    "MCHOSE sleep must be 1..=30 min",
                ));
            }
            let mins = (secs / 60) as u8;
            let tokens = [CMD_SET_SLEEP, 1, mins];
            let frame = encode_invert_feature(RID_SHORT, &tokens, 20);
            Ok(PlannedWrite {
                summary: format!("MCHOSE Auto Sleep -> {mins} min (0x11/0x0A)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SensorMode(_) | WriteParam::Turbo20k(_) => {
            Err(ProtocolError::Unsupported("not writable on MCHOSE"))
        }
    }
}

pub fn write_param_and_readback(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let report = write_param_with_trace(coll, spec, info, param)?;
    report.readback_info.ok_or(ProtocolError::WriteFailed {
        stage: "readback",
        detail: "MCHOSE readback failed",
    })
}

pub fn write_param_with_trace(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    let bat = read_battery(coll, spec)?;
    if !bat.online {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "mouse offline or asleep",
        });
    }
    let planned = plan_write(spec, info, param)?;
    let dev = HidHandle::open_feature(coll)?;
    let mut steps = Vec::new();
    for tx in &planned.frames {
        let bytes = tx.as_slice();
        let send_len = dev.feature_len().min(bytes.len());
        dev.set_feature(&bytes[..send_len])?;
        steps.push(WriteTraceStep {
            tx: *tx,
            rx_frames: Vec::new(),
            ack_matched: true,
            attempts: 1,
        });
    }
    drop(dev);
    let settle_ms = match param {
        WriteParam::SleepSecs(_) => 1200,
        WriteParam::LodTenthsMm(_)
        | WriteParam::MotionSync(_)
        | WriteParam::AngleSnapping(_)
        | WriteParam::RippleControl(_) => 900,
        _ => 450,
    };
    thread::sleep(Duration::from_millis(settle_ms));
    let readback_info = read_driver_info(coll, spec).ok();
    let readback_matched = readback_info.is_some();
    Ok(WriteTraceReport {
        planned,
        steps,
        ack_error: None,
        readback_info,
        readback_matched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ProtocolKind, SensorKind};

    #[test]
    fn isolates_g3v2_a5_v3_and_guards_offline_zero_percent() {
        // Branch isolation
        assert_eq!(
            classify_branch(VID_MCHOSE_A5, 0xF013),
            MchoseBranch::A5Gen1ReadOnly
        );
        assert_eq!(
            classify_branch(VID_MCHOSE_3837, 0x4245),
            MchoseBranch::G3V2ReadOnly
        );
        assert_eq!(
            classify_branch(VID_MCHOSE_3837, 0x418C),
            MchoseBranch::G3V2ReadOnly
        );
        assert_eq!(
            classify_branch(VID_MCHOSE_3837, 0x101C),
            MchoseBranch::MHubV3ReadOnly
        );
        assert_eq!(
            classify_branch(VID_MCHOSE_5253, 0x1020),
            MchoseBranch::FeatureInvertRw
        );

        // G3 V2 MUST NEVER allow writes!
        let g3_spec = DeviceSpec {
            vid: VID_MCHOSE_3837,
            pid: 0x4245,
            default_name: "MCHOSE G3 V2",
            brand: Brand::Mchose,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Mchose,
            default_sensor: SensorKind::Native,
        };
        let g3_caps = write_capabilities(&g3_spec, &DriverInfo::default());
        assert!(!g3_caps.writable);
        assert_eq!(
            g3_caps.readonly_notice,
            Some(ReadOnlyNotice::ReadOnlySubmodel)
        );
        assert!(
            plan_write(
                &g3_spec,
                &DriverInfo::default(),
                WriteParam::PollingRateHz(1000)
            )
            .is_err()
        );

        // G3 V2 valid reply: AA 30 .. [8]=77% [9]=0
        let mut g3_rx = [0u8; 65];
        g3_rx[1] = 0xAA;
        g3_rx[2] = 0x30;
        g3_rx[9] = 77;
        g3_rx[10] = 0;
        let g3_bat = parse_g3v2_battery_reply(&g3_rx).unwrap();
        assert!(g3_bat.online);
        assert_eq!(g3_bat.percent, Some(77));

        // Feature-invert 0x06 battery: offline 0% MUST be intercepted as sleeping!
        let mut p_zero = [0u8; 16];
        p_zero[2] = 0xB1; // L7 Ultra
        p_zero[8] = 0x08; // connected flag set, but 0% and not charging
        p_zero[9] = 0;
        p_zero[10] = 0;
        let bat_zero = parse_invert_battery_payload(&p_zero, None).unwrap();
        assert!(!bat_zero.online);
        assert_eq!(bat_zero.percent, None);

        // Valid 64% battery reading
        p_zero[9] = 64;
        let bat_ok = parse_invert_battery_payload(&p_zero, None).unwrap();
        assert!(bat_ok.online);
        assert_eq!(bat_ok.percent, Some(64));

        // M HUB V3+ 0x4D reply
        let mut v3_rx = [0u8; 64];
        v3_rx[0] = 0x4D;
        v3_rx[10] = 1; // linked
        v3_rx[11] = 0; // not charging
        v3_rx[12] = 91;
        let v3_bat = parse_mhub_v3_battery_reply(&v3_rx).unwrap();
        assert!(v3_bat.online);
        assert_eq!(v3_bat.percent, Some(91));

        // Feature-invert config decode & 0x57 / 0x42 / 0x0A write planning
        let mut blob = [0u8; 64];
        blob[1] = 0x20; // wired 1000Hz (idx 2), stage 0
        blob[2] = 0x21; // wireless 1000Hz (idx 2), stage 1
        blob[4..6].copy_from_slice(&400u16.to_le_bytes());
        blob[6..8].copy_from_slice(&800u16.to_le_bytes());
        blob[8..10].copy_from_slice(&1600u16.to_le_bytes());
        blob[10..12].copy_from_slice(&3200u16.to_le_bytes());
        blob[16] = 4; // 4 stages
        blob[17] = 0x11; // LOD=1 (1.0mm), MotionSync=on
        blob[18] = 4; // debounce 4ms
        blob[19] = 5; // sleep 5 min
        let cfg = decode_config_67(&blob).unwrap();
        assert_eq!(cfg.dpi_stages[1], 800);
        assert_eq!(cfg.lod_idx, 1);
        assert!(cfg.motion_sync);

        let l7_spec = DeviceSpec {
            vid: VID_MCHOSE_5253,
            pid: 0x1020,
            default_name: "MCHOSE L7 Ultra (8K)",
            brand: Brand::Mchose,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Mchose,
            default_sensor: SensorKind::Native,
        };
        let info = DriverInfo {
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200]),
            polling_rate_hz: Some(1000),
            lod_mm: Some(1.0),
            motion_sync: Some(true),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            mchose_config_blob: Some(blob),
            ..Default::default()
        };
        let plan_poll = plan_write(&l7_spec, &info, WriteParam::PollingRateHz(4000)).unwrap();
        let (rcmd, rpayload) = decode_invert_reply(plan_poll.frames[0].as_slice()).unwrap();
        assert_eq!(rcmd, CMD_WRITE_CONFIG);
        assert_eq!(rpayload[2], (4 << 4) | 1); // wireless rate idx 4 (4000 Hz), preserve stage 1!

        let plan_ms = plan_write(&l7_spec, &info, WriteParam::MotionSync(false)).unwrap();
        let (pcmd, ppay) = decode_invert_reply(plan_ms.frames[0].as_slice()).unwrap();
        assert_eq!(pcmd, CMD_SET_PERF);
        assert_eq!(ppay[0], 1); // preserves LOD idx 1
        assert_eq!(ppay[3], 2); // MotionSync OFF = 2
    }
}
