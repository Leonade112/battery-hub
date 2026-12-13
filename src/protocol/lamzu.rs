//! LAMZU Aurora (`VID 0x373E` strict LAMZU-only PID whitelist & `VID 0x37B0`) CompX Feature 0 protocol.
//!
//! Framing (CompX Feature Report 0 protocol):
//! - 65-byte Windows Feature Report ID `0` on `UsagePage 0xFFFF` (`feature_len` in `64..=65`).
//! - TX: `[0x00, 0x00, target, 0x00, page, len, cmd, args...]`
//!   (`target`: `0x00` dongle, `0x01` pairing, `0x02` mouse; `page`: `0x00` device, `0x01` profile).
//! - RX: `[0x00?, status, target, 0x00, page, len, cmd, payload...]`
//!   (`0xA0` = mouse asleep, `0xA1` = OK, `0xA2` = unsupported, `0xA3` = busy).
//! - Verified writes unlocked ONLY for hardware-confirmed LAMZU Aurora models (Inca 8K, Maya X,
//!   shared Aurora 1K/8K receivers); unverified PIDs remain safely read-only (`ReadOnlySubmodel`).

use std::thread;
use std::time::Duration;

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PerfLockReason, PlannedWrite, ProtocolError, RawFrame, ReadOnlyNotice,
    SensorMode, WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::{ConnectionMode, DeviceSpec, VID_LAMZU_37B0, VID_LAMZU_373E};

const FEATURE_BUF_LEN: usize = 65;

const STATUS_SLEEP: u8 = 0xA0;
const STATUS_OK: u8 = 0xA1;
const STATUS_UNSUPPORTED: u8 = 0xA2;
const STATUS_BUSY: u8 = 0xA3;

const TARGET_PAIRING: u8 = 0x01;
const TARGET_MOUSE: u8 = 0x02;

const PAGE_DEVICE: u8 = 0x00;
const PAGE_PROFILE: u8 = 0x01;

// Read commands
const CMD_READ_FW: u8 = 0x81;
const CMD_READ_BATTERY: u8 = 0x83;
const CMD_READ_PROFILE: u8 = 0x85;
const CMD_READ_SLEEP: u8 = 0x87;
const CMD_READ_DEBOUNCE: u8 = 0x88;
const CMD_READ_PAIRED_PID: u8 = 0x8B;

const CMD_READ_POLLING: u8 = 0x80;
const CMD_READ_DPI_STAGES: u8 = 0x81;
const CMD_READ_ACTIVE_STAGE: u8 = 0x82;
const CMD_READ_ANGLE_SNAP: u8 = 0x84;
const CMD_READ_LOD: u8 = 0x88;
const CMD_READ_MOTION_SYNC: u8 = 0x89;
const CMD_READ_RIPPLE: u8 = 0x8A;
const CMD_READ_COMPETITIVE: u8 = 0x93;

// Write commands
const CMD_WRITE_SLEEP: u8 = 0x07;
const CMD_WRITE_DEBOUNCE: u8 = 0x08;
const CMD_WRITE_POLLING: u8 = 0x00;
const CMD_WRITE_DPI_STAGES: u8 = 0x01;
const CMD_WRITE_ACTIVE_STAGE: u8 = 0x02;
const CMD_WRITE_ANGLE_SNAP: u8 = 0x04;
const CMD_WRITE_LOD: u8 = 0x08;
const CMD_WRITE_MOTION_SYNC: u8 = 0x09;
const CMD_WRITE_RIPPLE: u8 = 0x0A;

const DPI_MIN: u32 = 50;
const DPI_MAX: u32 = 30_000;
const DPI_STEP: u32 = 50;
const DEBOUNCE_MAX_MS: u8 = 15;

/// Returns `true` for LAMZU Aurora models whose CompX Feature 0 writes are verified in OpenMouse.
pub const fn is_verified_writable_pid(vid: u16, pid: u16) -> bool {
    matches!(
        (vid, pid),
        (VID_LAMZU_373E, 0x0016 | 0x001C | 0x001D | 0x001E)
            | (VID_LAMZU_37B0, 0x0001 | 0x0003 | 0x0009 | 0x000F | 0x0010)
    )
}

/// Returns `true` when the Aurora PID supports up to 8000 Hz polling (8K receiver / Maya X V2).
pub const fn is_8k_receiver(vid: u16, pid: u16) -> bool {
    matches!(
        (vid, pid),
        (VID_LAMZU_373E, 0x0016 | 0x001E)
            | (
                VID_LAMZU_37B0,
                0x0001 | 0x000C | 0x000E | 0x0010 | 0x0015 | 0x001B | 0x0027 | 0x002B
            )
    )
}

/// Resolves a paired LAMZU mouse name from the shared Aurora 1K/8K receiver `0x01/0x00/0x8B` reply.
pub const fn lookup_paired_model(vid: u16, pid: u16) -> Option<&'static str> {
    match (vid, pid) {
        (VID_LAMZU_373E, 0x0016) => Some("LAMZU Maya X V2"),
        (VID_LAMZU_373E, 0x001C..=0x001E) => Some("LAMZU Maya X"),
        (VID_LAMZU_37B0, 0x0005 | 0x000B | 0x000C) => Some("LAMZU Tachi"),
        (VID_LAMZU_37B0, 0x0007 | 0x000D | 0x000E) => Some("LAMZU Paro Aurora"),
        (VID_LAMZU_37B0, 0x0009 | 0x000F | 0x0010) => Some("LAMZU Inca 8K"),
        (VID_LAMZU_37B0, 0x0011 | 0x0013 | 0x0015) => Some("LAMZU Maya"),
        (VID_LAMZU_37B0, 0x0017 | 0x0019 | 0x001B) => Some("LAMZU Thorn"),
        (VID_LAMZU_37B0, 0x001F) => Some("LAMZU Maya X V2"),
        (VID_LAMZU_37B0, 0x0025 | 0x0027) => Some("LAMZU Atlantis OG Champion"),
        (VID_LAMZU_37B0, 0x0028 | 0x002B) => Some("LAMZU Atlantis Mini"),
        _ => None,
    }
}

/// Builds a 65-byte Windows Feature Report 0 frame for LAMZU Aurora.
pub fn build_feature_packet(target: u8, page: u8, cmd: u8, args: &[u8]) -> [u8; FEATURE_BUF_LEN] {
    let mut buf = [0u8; FEATURE_BUF_LEN];
    buf[0] = 0x00;
    buf[1] = 0x00;
    buf[2] = target;
    buf[3] = 0x00;
    buf[4] = page;
    buf[5] = (args.len().min(58)) as u8;
    buf[6] = cmd;
    let copy = args.len().min(58);
    buf[7..7 + copy].copy_from_slice(&args[..copy]);
    buf
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedReply {
    status: u8,
    page: u8,
    cmd: u8,
    payload: Vec<u8>,
}

fn parse_feature_reply(buf: &[u8]) -> Option<ParsedReply> {
    if buf.len() < 7 {
        return None;
    }
    let offset = if buf[0] == 0x00 && buf[1] >= 0xA0 {
        1
    } else if buf[0] >= 0xA0 {
        0
    } else {
        return None;
    };
    if buf.len() < offset + 6 {
        return None;
    }
    let status = buf[offset];
    let page = buf[offset + 3];
    let len = usize::from(buf[offset + 4]).min(buf.len().saturating_sub(offset + 6));
    let cmd = buf[offset + 5];
    let payload = buf[offset + 6..offset + 6 + len].to_vec();
    Some(ParsedReply {
        status,
        page,
        cmd,
        payload,
    })
}

/// Decodes a LAMZU Aurora polling rate byte (handles both 1K `0x01=1000` & 8K `0x10=1000` families).
pub const fn decode_polling_rate(code: u8) -> Option<u16> {
    match code {
        0x08 => Some(125),
        0x04 => Some(250),
        0x02 => Some(500),
        0x01 | 0x10 => Some(1000),
        0x20 => Some(2000),
        0x40 => Some(4000),
        0x80 => Some(8000),
        _ => None,
    }
}

/// Encodes polling rate Hz into the LAMZU Aurora code byte for `spec`.
pub const fn encode_polling_rate(spec: &DeviceSpec, hz: u16) -> Option<u8> {
    let eight_k =
        is_8k_receiver(spec.vid, spec.pid) && matches!(spec.connection, ConnectionMode::Wireless);
    match hz {
        125 if !eight_k => Some(0x08),
        250 if !eight_k => Some(0x04),
        500 => Some(0x02),
        1000 => Some(if eight_k { 0x10 } else { 0x01 }),
        2000 if eight_k => Some(0x20),
        4000 if eight_k => Some(0x40),
        8000 if eight_k => Some(0x80),
        _ => None,
    }
}

/// Decodes LAMZU Aurora LOD code (`0x87 = 0.7 mm`, `0x01 = 1.0 mm`, `0x02 = 2.0 mm`).
pub const fn decode_lod_mm(code: u8) -> Option<f32> {
    match code {
        0x87 => Some(0.7),
        0x01 => Some(1.0),
        0x02 => Some(2.0),
        _ => None,
    }
}

/// Encodes LOD tenths of mm into LAMZU Aurora code.
pub const fn encode_lod_tenths(tenths_mm: u8) -> Option<u8> {
    match tenths_mm {
        7 => Some(0x87),
        10 => Some(0x01),
        20 => Some(0x02),
        _ => None,
    }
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

fn feature_tx_rx(
    dev: &HidHandle,
    target: u8,
    page: u8,
    cmd: u8,
    args: &[u8],
    attempts: u8,
) -> Result<(ParsedReply, RawFrame), ProtocolError> {
    let pkt = build_feature_packet(target, page, cmd, args);
    dev.set_feature(&pkt)?;
    let mut last_sleep_raw = None;
    for _ in 0..attempts {
        thread::sleep(Duration::from_millis(30));
        let Ok(raw_buf) = dev.get_feature(0) else {
            continue;
        };
        let Some(reply) = parse_feature_reply(&raw_buf) else {
            continue;
        };
        if reply.cmd != cmd || reply.page != page {
            continue;
        }
        let rf = RawFrame::from_slice(&raw_buf);
        match reply.status {
            STATUS_OK => return Ok((reply, rf)),
            STATUS_BUSY => continue,
            STATUS_SLEEP => {
                last_sleep_raw = Some((reply, rf));
                continue;
            }
            STATUS_UNSUPPORTED => return Ok((reply, rf)),
            _ => continue,
        }
    }
    if let Some(slp) = last_sleep_raw {
        return Ok(slp);
    }
    Err(ProtocolError::InvalidReply("LAMZU Aurora feature timeout"))
}

/// Parses a LAMZU Aurora `0x00/0x83` battery reply into `BatteryInfo`.
pub fn parse_battery_reply(raw_buf: &[u8]) -> Result<BatteryInfo, ProtocolError> {
    let Some(reply) = parse_feature_reply(raw_buf) else {
        return Err(ProtocolError::InvalidReply("invalid LAMZU battery reply"));
    };
    let rf = Some(RawFrame::from_slice(raw_buf));
    if reply.status == STATUS_SLEEP {
        return Ok(BatteryInfo::offline(None, None, rf));
    }
    if reply.status != STATUS_OK && reply.status != STATUS_UNSUPPORTED {
        return Err(ProtocolError::InvalidReply(
            "unexpected LAMZU battery status",
        ));
    }
    if reply.payload.len() < 2 {
        return Err(ProtocolError::InvalidReply(
            "LAMZU battery payload too short",
        ));
    }
    let charging = reply.payload[0] == 1;
    let raw_pct = reply.payload[1];
    if raw_pct > 100 {
        return Err(ProtocolError::InvalidReply("LAMZU battery > 100%"));
    }
    if !charging && raw_pct == 0 {
        // Guard against sleeping/uninitialized 0% glitch.
        return Ok(BatteryInfo::offline(None, None, rf));
    }
    let pct = if charging && raw_pct == 100 {
        99
    } else {
        raw_pct
    };
    Ok(BatteryInfo {
        online: true,
        percent: Some(pct),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: rf,
        raw_online: None,
    })
}

/// Lightweight battery-only query (`0x00/0x83`). Never wakes a sleeping mouse.
pub fn read_battery(
    coll: &HidCollection,
    _spec: &DeviceSpec,
) -> Result<BatteryInfo, ProtocolError> {
    let dev = HidHandle::open_feature(coll)?;
    let (reply, rf) = feature_tx_rx(&dev, TARGET_MOUSE, PAGE_DEVICE, CMD_READ_BATTERY, &[], 3)?;
    if reply.status == STATUS_SLEEP {
        return Ok(BatteryInfo::offline(None, None, Some(rf)));
    }
    parse_battery_reply(rf.as_slice())
}

/// Decodes LAMZU Aurora `0x01/0x81` DPI stages payload (`[profile, count, (x_hi, x_lo, y_hi, y_lo)...]`).
pub fn decode_dpi_stages(payload: &[u8]) -> Option<Vec<(u32, u32)>> {
    if payload.len() < 2 {
        return None;
    }
    let count = usize::from(payload[1]).clamp(1, 6);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = 2 + i * 4;
        if off + 4 > payload.len() {
            break;
        }
        let x = u32::from(u16::from_be_bytes([payload[off], payload[off + 1]]));
        let y = u32::from(u16::from_be_bytes([payload[off + 2], payload[off + 3]]));
        if (50..=50_000).contains(&x) {
            out.push((x, if (50..=50_000).contains(&y) { y } else { x }));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Reads full LAMZU Aurora driver configuration on demand.
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let dev = HidHandle::open_feature(coll)?;
    let mut info = DriverInfo::default();

    // Shared Aurora receivers (`37B0:0001/0003`) can report paired mouse VID/PID.
    if spec.vid == VID_LAMZU_37B0
        && matches!(spec.pid, 0x0001 | 0x0003)
        && let Ok((rep, _)) = feature_tx_rx(
            &dev,
            TARGET_PAIRING,
            PAGE_DEVICE,
            CMD_READ_PAIRED_PID,
            &[0x02],
            2,
        )
        && rep.status == STATUS_OK
        && rep.payload.len() >= 5
    {
        let p_vid = u16::from_be_bytes([rep.payload[1], rep.payload[2]]);
        let p_pid = u16::from_be_bytes([rep.payload[3], rep.payload[4]]);
        info.detected_model = lookup_paired_model(p_vid, p_pid);
    }

    let profile = feature_tx_rx(&dev, TARGET_MOUSE, PAGE_DEVICE, CMD_READ_PROFILE, &[], 3)
        .ok()
        .filter(|(r, _)| r.status == STATUS_OK && !r.payload.is_empty() && r.payload[0] >= 1)
        .map(|(r, _)| r.payload[0])
        .unwrap_or(1);
    info.active_profile = Some(profile);

    if let Ok((rep, _)) = feature_tx_rx(&dev, TARGET_MOUSE, PAGE_DEVICE, CMD_READ_FW, &[], 2)
        && rep.status == STATUS_OK
        && !rep.payload.is_empty()
    {
        let fw: String = rep
            .payload
            .iter()
            .take_while(|&&b| b != 0)
            .filter(|&&b| b.is_ascii_graphic() || b == b' ')
            .map(|&b| b as char)
            .collect();
        if !fw.is_empty() {
            info.mouse_firmware = Some(fw);
        }
    }

    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_READ_DPI_STAGES,
        &[profile, 6],
        3,
    ) && rep.status == STATUS_OK
        && let Some(stages) = decode_dpi_stages(&rep.payload)
    {
        let x_list: Vec<u32> = stages.iter().map(|(x, _)| *x).collect();
        let active_idx = feature_tx_rx(
            &dev,
            TARGET_MOUSE,
            PAGE_PROFILE,
            CMD_READ_ACTIVE_STAGE,
            &[profile],
            3,
        )
        .ok()
        .filter(|(r, _)| r.status == STATUS_OK && r.payload.len() >= 2 && r.payload[1] >= 1)
        .map(|(r, _)| r.payload[1].min(x_list.len() as u8))
        .unwrap_or(1);
        info.active_dpi_stage = Some(active_idx);
        info.active_dpi = x_list.get(usize::from(active_idx - 1)).copied();
        info.dpi_stages = Some(x_list);
    }

    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_READ_POLLING,
        &[profile],
        3,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 2
    {
        info.polling_rate_hz = decode_polling_rate(rep.payload[1]);
    }

    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_READ_LOD,
        &[profile],
        3,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 2
    {
        info.lod_mm = decode_lod_mm(rep.payload[1]);
    }

    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_DEVICE,
        CMD_READ_SLEEP,
        &[profile],
        3,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 3
    {
        let secs = u16::from_be_bytes([rep.payload[1], rep.payload[2]]);
        if (10..=3600).contains(&secs) {
            info.sleep_secs = Some(secs);
        }
    }

    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_DEVICE,
        CMD_READ_DEBOUNCE,
        &[profile],
        3,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 2
        && rep.payload[1] <= DEBOUNCE_MAX_MS
    {
        info.debounce_ms = Some(rep.payload[1]);
    }

    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_READ_MOTION_SYNC,
        &[profile],
        2,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 2
    {
        info.motion_sync = Some(rep.payload[1] == 1);
    }
    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_READ_ANGLE_SNAP,
        &[profile],
        2,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 2
    {
        info.angle_snapping = Some(rep.payload[1] == 1);
    }
    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_READ_RIPPLE,
        &[profile],
        2,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 2
    {
        info.ripple_control = Some(rep.payload[1] == 1);
    }
    if let Ok((rep, _)) = feature_tx_rx(
        &dev,
        TARGET_MOUSE,
        PAGE_PROFILE,
        CMD_READ_COMPETITIVE,
        &[profile],
        2,
    ) && rep.status == STATUS_OK
        && rep.payload.len() >= 2
    {
        info.sensor_mode = Some(if rep.payload[1] == 1 {
            SensorMode::Competitive
        } else {
            SensorMode::Standard
        });
    }

    Ok(info)
}

pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if !is_verified_writable_pid(spec.vid, spec.pid) {
        return WriteCaps {
            writable: false,
            sensor_mode_lock: info.sensor_mode.map(|_| PerfLockReason::UnverifiedModel),
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    let polling_rates =
        if is_8k_receiver(spec.vid, spec.pid) && spec.connection == ConnectionMode::Wireless {
            vec![500, 1000, 2000, 4000, 8000]
        } else {
            vec![125, 250, 500, 1000]
        };
    WriteCaps {
        writable: true,
        can_edit_dpi: info.active_dpi.is_some() && info.dpi_stages.is_some(),
        dpi_min: DPI_MIN,
        dpi_max: DPI_MAX,
        dpi_button_step: DPI_STEP,
        dpi_fine_step: None,
        polling_rates: if info.polling_rate_hz.is_some() {
            polling_rates
        } else {
            Vec::new()
        },
        lod_tenths_mm: if info.lod_mm.is_some() {
            vec![7, 10, 20]
        } else {
            Vec::new()
        },
        sleep_secs: if info.sleep_secs.is_some() {
            vec![10, 30, 60, 300, 600, 1800]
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
        sensor_modes: Vec::new(),
        sensor_mode_lock: info.sensor_mode.map(|_| PerfLockReason::UnverifiedModel),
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
    if !is_verified_writable_pid(spec.vid, spec.pid) {
        return Err(ProtocolError::Unsupported(
            "this LAMZU Aurora model is read-only pending hardware verification",
        ));
    }
    let profile = info.active_profile.unwrap_or(1);
    match param {
        WriteParam::ActiveDpiStage(stage) => {
            let max_s = info.dpi_stages.as_ref().map_or(6, Vec::len) as u8;
            if stage < 1 || stage > max_s {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let pkt = build_feature_packet(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_WRITE_ACTIVE_STAGE,
                &[profile, stage],
            );
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora Active DPI Stage -> {stage}"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            let mut stages = info
                .dpi_stages
                .clone()
                .unwrap_or_else(|| vec![400, 800, 1600, 3200]);
            if stage < 1 || usize::from(stage) > stages.len() {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let aligned = align_dpi(dpi);
            stages[usize::from(stage - 1)] = aligned;
            let mut args = Vec::with_capacity(2 + stages.len() * 4);
            args.push(profile);
            args.push(stages.len() as u8);
            for s in &stages {
                let v = *s as u16;
                let [hi, lo] = v.to_be_bytes();
                args.extend_from_slice(&[hi, lo, hi, lo]);
            }
            let pkt = build_feature_packet(TARGET_MOUSE, PAGE_PROFILE, CMD_WRITE_DPI_STAGES, &args);
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora Stage {stage} DPI -> {aligned}"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            let code = encode_polling_rate(spec, hz).ok_or(ProtocolError::InvalidParam(
                "unsupported LAMZU polling rate",
            ))?;
            let pkt = build_feature_packet(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_WRITE_POLLING,
                &[profile, code],
            );
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora Polling Rate -> {hz} Hz (0x{code:02X})"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: true,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            let code = encode_lod_tenths(tenths)
                .ok_or(ProtocolError::InvalidParam("unsupported LAMZU LOD"))?;
            let pkt =
                build_feature_packet(TARGET_MOUSE, PAGE_PROFILE, CMD_WRITE_LOD, &[profile, code]);
            Ok(PlannedWrite {
                summary: format!(
                    "LAMZU Aurora LOD -> {:.1} mm (0x{code:02X})",
                    f32::from(tenths) / 10.0
                ),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SleepSecs(secs) => {
            if !(10..=1800).contains(&secs) {
                return Err(ProtocolError::InvalidParam("LAMZU sleep out of range"));
            }
            let [hi, lo] = secs.to_be_bytes();
            let pkt = build_feature_packet(
                TARGET_MOUSE,
                PAGE_DEVICE,
                CMD_WRITE_SLEEP,
                &[profile, hi, lo],
            );
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora Auto Sleep -> {secs}s"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DebounceMs(ms) => {
            if ms > DEBOUNCE_MAX_MS {
                return Err(ProtocolError::InvalidParam("LAMZU debounce > 15ms"));
            }
            let pkt = build_feature_packet(
                TARGET_MOUSE,
                PAGE_DEVICE,
                CMD_WRITE_DEBOUNCE,
                &[profile, ms],
            );
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora Debounce -> {ms} ms"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::MotionSync(on) => {
            let pkt = build_feature_packet(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_WRITE_MOTION_SYNC,
                &[profile, u8::from(on)],
            );
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora MotionSync -> {on}"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::AngleSnapping(on) => {
            let pkt = build_feature_packet(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_WRITE_ANGLE_SNAP,
                &[profile, u8::from(on)],
            );
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora AngleSnapping -> {on}"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::RippleControl(on) => {
            let pkt = build_feature_packet(
                TARGET_MOUSE,
                PAGE_PROFILE,
                CMD_WRITE_RIPPLE,
                &[profile, u8::from(on)],
            );
            Ok(PlannedWrite {
                summary: format!("LAMZU Aurora RippleControl -> {on}"),
                frames: vec![RawFrame::from_slice(&pkt)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SensorMode(_) | WriteParam::Turbo20k(_) => {
            Err(ProtocolError::Unsupported("not writable on LAMZU Aurora"))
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
    if let Some(err) = report.ack_error {
        return Err(ProtocolError::WriteFailed {
            stage: "ack",
            detail: if err.contains("sleep") {
                "mouse asleep"
            } else {
                "feature write rejected"
            },
        });
    }
    report.readback_info.ok_or(ProtocolError::WriteFailed {
        stage: "readback",
        detail: "readback failed",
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
    let mut ack_error = None;

    for tx in &planned.frames {
        let bytes = tx.as_slice();
        dev.set_feature(bytes)?;
        thread::sleep(Duration::from_millis(45));
        let mut rx_frames = Vec::new();
        let mut matched = false;
        if let Ok(raw) = dev.get_feature(0) {
            if let Some(rep) = parse_feature_reply(&raw) {
                matched = rep.status == STATUS_OK;
                if rep.status == STATUS_SLEEP {
                    ack_error = Some("mouse asleep (0xA0)".to_string());
                } else if rep.status == STATUS_UNSUPPORTED {
                    ack_error = Some("command unsupported (0xA2)".to_string());
                }
            }
            rx_frames.push((45, RawFrame::from_slice(&raw)));
        }
        steps.push(WriteTraceStep {
            tx: *tx,
            rx_frames,
            ack_matched: matched,
            attempts: 1,
        });
    }
    drop(dev);
    if planned.needs_reconnect_delay {
        thread::sleep(Duration::from_millis(250));
    }
    let readback_info = read_driver_info(coll, spec).ok();
    let readback_matched = readback_info.is_some() && ack_error.is_none();
    Ok(WriteTraceReport {
        planned,
        steps,
        ack_error,
        readback_info,
        readback_matched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ProtocolKind, SensorKind, lookup_device};

    #[test]
    fn strict_373e_whitelist_rejects_non_lamzu_oems() {
        // Real LAMZU Maya X PIDs on 0x373E match
        assert_eq!(lookup_device(0x373E, 0x001C).unwrap().brand, Brand::Lamzu);
        assert_eq!(lookup_device(0x373E, 0x001E).unwrap().brand, Brand::Lamzu);

        // Non-LAMZU OEM PIDs on shared VID 0x373E MUST NEVER match!
        for non_lamzu_pid in [
            0x006A, 0x006B, // CRDRAKO
            0x0032, 0x0033, 0x0054, 0x0084, // LunaFury
            0x0046, 0x0047, 0x0021, 0x0022, 0x003A, 0x003B, // Attack Shark
            0x0066, 0x0067, 0x0009, 0x000A, // Vancer
            0x0098, 0x0099, // RAWM
        ] {
            assert!(
                lookup_device(0x373E, non_lamzu_pid).is_none(),
                "non-LAMZU OEM 373E:{non_lamzu_pid:04X} must NOT be claimed as LAMZU"
            );
        }

        // DFU bootloaders on 0x37B0 MUST be excluded
        for bl_pid in [0x0002, 0x0004, 0x0008, 0x000A] {
            assert!(lookup_device(0x37B0, bl_pid).is_none());
        }
    }

    #[test]
    fn decodes_aurora_battery_sleep_and_plans_polling_and_dpi() {
        // Online battery: 82%, discharging
        let mut ok_buf = [0u8; 65];
        ok_buf[1] = STATUS_OK;
        ok_buf[2] = TARGET_MOUSE;
        ok_buf[4] = PAGE_DEVICE;
        ok_buf[5] = 2;
        ok_buf[6] = CMD_READ_BATTERY;
        ok_buf[7] = 0; // not charging
        ok_buf[8] = 82;
        let bat = parse_battery_reply(&ok_buf).unwrap();
        assert!(bat.online);
        assert_eq!(bat.percent, Some(82));
        assert_eq!(bat.charging, Some(false));

        // 0% while not charging is intercepted as sleeping
        ok_buf[8] = 0;
        let zero_bat = parse_battery_reply(&ok_buf).unwrap();
        assert!(!zero_bat.online);

        // Verified Inca 8K receiver plans 4000 Hz as 0x40; unverified Paro stays read-only
        let inca_spec = DeviceSpec {
            vid: VID_LAMZU_37B0,
            pid: 0x0010,
            default_name: "LAMZU Inca 8K",
            brand: Brand::Lamzu,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Lamzu,
            default_sensor: SensorKind::Native,
        };
        let info = DriverInfo {
            active_profile: Some(1),
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200]),
            polling_rate_hz: Some(1000),
            lod_mm: Some(1.0),
            ..Default::default()
        };
        let plan = plan_write(&inca_spec, &info, WriteParam::PollingRateHz(4000)).unwrap();
        assert_eq!(plan.frames[0].as_slice()[6], CMD_WRITE_POLLING);
        assert_eq!(plan.frames[0].as_slice()[8], 0x40);

        let paro_spec = DeviceSpec {
            pid: 0x000E,
            default_name: "LAMZU Paro Aurora (8K)",
            ..inca_spec
        };
        let paro_caps = write_capabilities(&paro_spec, &info);
        assert!(!paro_caps.writable);
        assert_eq!(
            paro_caps.readonly_notice,
            Some(ReadOnlyNotice::ReadOnlySubmodel)
        );
    }
}
