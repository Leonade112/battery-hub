//! Endgame Gear native HID protocol (`VID 0x3367`).
//!
//! Strictly splits the two hardware generations by HID Collection feature (NEVER by PID alone,
//! because `3367:1970` is shared by both the older OP1we receiver and the newer OP1w/XM2w 4K dongle):
//!
//! 1. **Gen 1 WE-series (XM2we / OP1we)**:
//!    - Command channel: `UsagePage 0xFF02`, `Usage 0x0002`, Feature Report `0x08` (`feature_len >= 17`)
//!    - Notification channel: sibling `UsagePage 0xFF01`, Input Report `0x09` (`input_len >= 17`)
//!    - Checksum: `sum(report_id + 15 bytes) + byte16 == 0x55`.
//!    - Battery: `cmd 0x04` -> `09 04 00 .. level@6 chg@7`.
//!    - Verified EEPROM RW (`cmd 0x08` read / `cmd 0x07` write + read-back): DPI (50..=12800 step 50),
//!      active DPI stage, polling rate (`125/250/500/1000 Hz`), LOD (`1.0 / 2.0 mm`).
//! 2. **Gen 2 4K Receiver (`3367:1970`, OP1w 4K v1/v2 & XM2w 4K v1/v2)**:
//!    - Channel: `UsagePage 0xFF01`, `Usage 0x0002`, Feature Report `0xA1` (`feature_len >= 64`).
//!    - Battery: `A1 B4 00` -> `get_feature(0xA1)`: `status 0x01` = `level@16`, `0x08/0x11` = asleep.
//!    - **Sleep safety**: NEVER sends `0x0F` wake/probe when `0xB4` returns asleep (`0x08/0x11`) or
//!      during background battery polling!
//!    - Model ID: `A1 0E 00` while awake -> `1972/1984` (OP1w 4K v1/v2), `1968/1982` (XM2w 4K v1/v2).
//!    - Strictly read-only (`ReadOnlySubmodel`) in this release.

use std::thread;
use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PlannedWrite, PolledSlot, ProtocolError, RawFrame, ReadOnlyNotice,
    WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::{DeviceSpec, VID_ENDGAME_GEAR};

const WE_REPORT_CMD: u8 = 0x08;
const WE_REPORT_NOTIFY: u8 = 0x09;
const WE_CSUM_TARGET: u8 = 0x55;
const WE_CMD_POWER: u8 = 0x04;
const WE_CMD_WRITE_EEPROM: u8 = 0x07;
const WE_CMD_READ_EEPROM: u8 = 0x08;

const WE_OFF_RATE: u16 = 0x0000;
const WE_OFF_ACTIVE_STAGE: u16 = 0x0004;
const WE_OFF_LOD: u16 = 0x000A;
const WE_OFF_DPI_STAGES: u16 = 0x000C;
const WE_OFF_DEBOUNCE: u16 = 0x00A9;

const GEN2_REPORT_ID: u8 = 0xA1;
const GEN2_CMD_INFO: u8 = 0x0E;
const GEN2_CMD_BATTERY: u8 = 0xB4;
const GEN2_STATUS_OK: u8 = 0x01;
const GEN2_STATUS_BUSY: u8 = 0x03;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EggGeneration {
    Gen1We,
    Gen2Wireless4k,
}

/// Strictly classifies a `0x3367` HID collection by its UsagePage + Feature length (never PID alone).
pub const fn classify_collection(coll: &HidCollection) -> Option<EggGeneration> {
    if coll.usage_page == 0xFF01 && coll.usage == 0x0002 && coll.feature_len >= 64 {
        Some(EggGeneration::Gen2Wireless4k)
    } else if coll.usage_page == 0xFF02 && coll.usage == 0x0002 && coll.feature_len >= 17 {
        Some(EggGeneration::Gen1We)
    } else {
        None
    }
}

pub fn collection_matches(coll: &HidCollection, _spec: &DeviceSpec) -> bool {
    classify_collection(coll).is_some()
}

pub const fn collection_priority(coll: &HidCollection) -> u8 {
    match classify_collection(coll) {
        Some(EggGeneration::Gen2Wireless4k) => 0,
        Some(EggGeneration::Gen1We) => 1,
        None => 2,
    }
}

pub const fn gen2_mouse_name(mouse_pid: u16) -> Option<&'static str> {
    match mouse_pid {
        0x1972 => Some("Endgame Gear OP1w 4k"),
        0x1984 => Some("Endgame Gear OP1w 4k v2"),
        0x1968 => Some("Endgame Gear XM2w 4k"),
        0x1982 => Some("Endgame Gear XM2w 4k v2"),
        _ => None,
    }
}

pub fn canonical_key_for_pid(pid: u16) -> String {
    let base = match pid {
        0x1962 => 0x1961,
        _ => pid,
    };
    format!("{VID_ENDGAME_GEAR:04x}_{base:04x}")
}

pub fn align_dpi(dpi: u32) -> u32 {
    let clamped = dpi.clamp(50, 12_800);
    ((clamped + 25) / 50 * 50).clamp(50, 12_800)
}

pub fn step_dpi_by(current: u32, delta: i32) -> u32 {
    let aligned = align_dpi(current);
    let step = if delta.unsigned_abs() < 50 {
        if delta < 0 { -50 } else { 50 }
    } else {
        delta
    };
    let next = (i64::from(aligned) + i64::from(step)).clamp(50, 12_800) as u32;
    align_dpi(next)
}

// ---------------------------------------------------------------------------
// Gen 1 WE-series (`FF02:0002` Feature 0x08 <-> `FF01` Input 0x09)
// ---------------------------------------------------------------------------

pub fn we_checksum(bytes_0_to_15: &[u8]) -> u8 {
    bytes_0_to_15
        .iter()
        .fold(WE_CSUM_TARGET, |acc, &b| acc.wrapping_sub(b))
}

pub fn we_build_cmd(cmd: u8, data: &[u8]) -> [u8; 17] {
    let mut frame = [0u8; 17];
    frame[0] = WE_REPORT_CMD;
    frame[1] = cmd;
    let n = data.len().min(14);
    frame[2..2 + n].copy_from_slice(&data[..n]);
    frame[16] = we_checksum(&frame[..16]);
    frame
}

pub fn we_build_read_eeprom(addr: u16, len: u8) -> [u8; 17] {
    let [hi, lo] = addr.to_be_bytes();
    we_build_cmd(WE_CMD_READ_EEPROM, &[0, hi, lo, len])
}

pub fn we_build_write_eeprom(addr: u16, data: &[u8]) -> [u8; 17] {
    let [hi, lo] = addr.to_be_bytes();
    let n = data.len().min(8);
    let mut payload = [0u8; 12];
    payload[0] = 0;
    payload[1] = hi;
    payload[2] = lo;
    payload[3] = n as u8;
    payload[4..4 + n].copy_from_slice(&data[..n]);
    we_build_cmd(WE_CMD_WRITE_EEPROM, &payload[..4 + n])
}

pub fn we_pack_scalar(val: u8) -> [u8; 2] {
    [val, WE_CSUM_TARGET.wrapping_sub(val)]
}

pub fn we_unpack_scalar(val: u8, crc: u8) -> Option<u8> {
    (WE_CSUM_TARGET.wrapping_sub(val) == crc).then_some(val)
}

pub fn we_pack_dpi_stage(x_dpi: u32, y_dpi: u32, flags: u8) -> [u8; 4] {
    let x = ((align_dpi(x_dpi) / 50) - 1) as u8;
    let y = ((align_dpi(y_dpi) / 50) - 1) as u8;
    let crc = WE_CSUM_TARGET
        .wrapping_sub(x)
        .wrapping_sub(y)
        .wrapping_sub(flags);
    [x, y, flags, crc]
}

pub fn we_unpack_dpi_stage(bytes: &[u8]) -> Option<(u32, u32, u8)> {
    if bytes.len() < 4 {
        return None;
    }
    let crc = WE_CSUM_TARGET
        .wrapping_sub(bytes[0])
        .wrapping_sub(bytes[1])
        .wrapping_sub(bytes[2]);
    if crc != bytes[3] {
        return None;
    }
    Some((
        (u32::from(bytes[0]) + 1) * 50,
        (u32::from(bytes[1]) + 1) * 50,
        bytes[2],
    ))
}

pub fn we_parse_power_reply(frame: &[u8]) -> Option<(u8, bool)> {
    if frame.len() >= 8
        && frame[0] == WE_REPORT_NOTIFY
        && frame[1] == WE_CMD_POWER
        && frame[2] == 0
        && frame[6] <= 100
    {
        Some((frame[6], frame[7] != 0))
    } else {
        None
    }
}

fn find_we_notify_col<'a>(
    cmd_coll: &HidCollection,
    all_colls: &'a [HidCollection],
) -> Option<&'a HidCollection> {
    let sibling = cmd_coll.physical_sibling_key();
    all_colls
        .iter()
        .find(|c| {
            c.vid == cmd_coll.vid
                && c.pid == cmd_coll.pid
                && c.usage_page == 0xFF01
                && c.input_len >= 17
                && c.physical_sibling_key() == sibling
        })
        .or_else(|| {
            all_colls.iter().find(|c| {
                c.vid == cmd_coll.vid
                    && c.pid == cmd_coll.pid
                    && c.usage_page == 0xFF01
                    && c.input_len >= 17
            })
        })
}

fn we_transact(
    tx: &HidHandle,
    rx: &HidHandle,
    req: &[u8; 17],
    timeout_ms: u64,
    mut accept: impl FnMut(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    rx.flush();
    tx.set_feature(req).ok()?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, timeout_ms as u128) as u32;
        let Ok(frame) = rx.read_report(rem) else {
            break;
        };
        if accept(&frame) {
            return Some(frame);
        }
    }
    None
}

fn we_read_eeprom(tx: &HidHandle, rx: &HidHandle, addr: u16, len: u8) -> Option<Vec<u8>> {
    let req = we_build_read_eeprom(addr, len);
    let frame = we_transact(tx, rx, &req, 450, |r| {
        r.len() >= 6 + usize::from(len)
            && r[0] == WE_REPORT_NOTIFY
            && r[1] == WE_CMD_READ_EEPROM
            && r[2] == 0
            && r[4] == (addr as u8)
            && r[5] == len
    })?;
    Some(frame[6..6 + usize::from(len)].to_vec())
}

fn read_we_battery(
    cmd_coll: &HidCollection,
    all_colls: &[HidCollection],
) -> Result<BatteryInfo, ProtocolError> {
    let Some(notify_coll) = find_we_notify_col(cmd_coll, all_colls) else {
        return Ok(BatteryInfo::offline(None, None, None));
    };
    let rx = HidHandle::open_read_only(notify_coll).or_else(|_| HidHandle::open_rw(notify_coll))?;
    let tx = HidHandle::open_feature(cmd_coll)?;
    let req = we_build_cmd(WE_CMD_POWER, &[]);
    if let Some(frame) = we_transact(&tx, &rx, &req, 500, |r| we_parse_power_reply(r).is_some())
        && let Some((pct, chg)) = we_parse_power_reply(&frame)
    {
        if pct == 0 && !chg {
            return Ok(BatteryInfo::offline(
                None,
                None,
                Some(RawFrame::from_slice(&frame)),
            ));
        }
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
    Ok(BatteryInfo::offline(None, None, None))
}

fn read_we_driver_info(
    cmd_coll: &HidCollection,
    all_colls: &[HidCollection],
) -> Result<DriverInfo, ProtocolError> {
    let mut info = DriverInfo {
        egg_is_gen1_we: true,
        ..DriverInfo::default()
    };
    let Some(notify_coll) = find_we_notify_col(cmd_coll, all_colls) else {
        return Ok(info);
    };
    let rx = HidHandle::open_read_only(notify_coll).or_else(|_| HidHandle::open_rw(notify_coll))?;
    let tx = HidHandle::open_feature(cmd_coll)?;

    // Header 0x00..0x0C: rate@0, stage_count@2, active_stage@4, lod@10
    if let Some(hdr) = we_read_eeprom(&tx, &rx, WE_OFF_RATE, 8) {
        if let Some(rate_code) = we_unpack_scalar(hdr[0], hdr[1]) {
            info.polling_rate_hz = match rate_code {
                1 => Some(1000),
                2 => Some(500),
                4 => Some(250),
                8 => Some(125),
                _ => None,
            };
        }
        let stage_count = we_unpack_scalar(hdr[2], hdr[3]).unwrap_or(4).clamp(1, 8);
        let active_idx = we_unpack_scalar(hdr[4], hdr[5])
            .unwrap_or(0)
            .min(stage_count - 1);
        info.active_dpi_stage = Some(active_idx + 1);

        let mut stages = Vec::with_capacity(usize::from(stage_count));
        for i in 0..stage_count {
            let addr = WE_OFF_DPI_STAGES + u16::from(i) * 4;
            if let Some(raw) = we_read_eeprom(&tx, &rx, addr, 4)
                && let Some((x, _, _)) = we_unpack_dpi_stage(&raw)
            {
                stages.push(x);
            } else {
                break;
            }
        }
        if let Some(&dpi) = stages.get(usize::from(active_idx)) {
            info.active_dpi = Some(dpi);
        }
        if !stages.is_empty() {
            info.dpi_stages = Some(stages);
        }
    }

    if let Some(lod_raw) = we_read_eeprom(&tx, &rx, WE_OFF_LOD, 2)
        && let Some(code) = we_unpack_scalar(lod_raw[0], lod_raw[1])
    {
        info.lod_mm = match code {
            1 => Some(1.0),
            2 => Some(2.0),
            _ => None,
        };
    }

    if let Some(adv) = we_read_eeprom(&tx, &rx, WE_OFF_DEBOUNCE, 6) {
        if let Some(db) = we_unpack_scalar(adv[0], adv[1]) {
            info.debounce_ms = Some(db);
        }
        if let Some(slp) = we_unpack_scalar(adv[4], adv[5])
            && slp > 0
        {
            info.sleep_secs = Some(u16::from(slp) * 10);
        }
    }

    Ok(info)
}

// ---------------------------------------------------------------------------
// Gen 2 4K Receiver (`3367:1970`, `FF01:0002`, Feature Report 0xA1 64B, Read-Only)
// ---------------------------------------------------------------------------

pub fn gen2_build_request(cmd: u8, target: u8) -> [u8; 64] {
    let mut frame = [0u8; 64];
    frame[0] = GEN2_REPORT_ID;
    frame[1] = cmd;
    frame[2] = target;
    frame
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gen2Battery {
    Level(u8),
    Asleep,
    Busy,
}

pub fn gen2_parse_battery(frame: &[u8]) -> Option<Gen2Battery> {
    if frame.len() < 20 || frame[0] != GEN2_REPORT_ID {
        return None;
    }
    match frame[1] {
        GEN2_STATUS_OK if frame[16] <= 100 => Some(Gen2Battery::Level(frame[16])),
        0x08 | 0x11 => Some(Gen2Battery::Asleep),
        GEN2_STATUS_BUSY => Some(Gen2Battery::Busy),
        _ => None,
    }
}

pub fn gen2_parse_info_pid(frame: &[u8]) -> Option<u16> {
    if frame.len() >= 20
        && frame[0] == GEN2_REPORT_ID
        && frame[1] == GEN2_STATUS_OK
        && frame[16] == 0x67
        && frame[17] == 0x33
    {
        Some(u16::from_le_bytes([frame[18], frame[19]]))
    } else {
        None
    }
}

fn gen2_command(handle: &HidHandle, cmd: u8, target: u8) -> Option<Vec<u8>> {
    handle.set_feature(&gen2_build_request(cmd, target)).ok()?;
    for attempt in 0..3u64 {
        thread::sleep(Duration::from_millis(120 + attempt * 80));
        let raw = handle.get_feature(GEN2_REPORT_ID).ok()?;
        if raw.len() >= 20 && raw[0] == GEN2_REPORT_ID && raw[1] != GEN2_STATUS_BUSY {
            return Some(raw);
        }
    }
    None
}

fn read_gen2_battery(
    coll: &HidCollection,
) -> Result<(BatteryInfo, Option<&'static str>), ProtocolError> {
    let handle = HidHandle::open_feature(coll)?;
    // NEVER send `0x0F` wake/probe on background battery polls or when `0xB4` returns asleep (`0x08`/`0x11`)!
    let Some(raw) = gen2_command(&handle, GEN2_CMD_BATTERY, 0x00) else {
        return Ok((BatteryInfo::offline(None, None, None), None));
    };
    match gen2_parse_battery(&raw) {
        Some(Gen2Battery::Level(pct)) if pct > 0 => {
            let model = gen2_command(&handle, GEN2_CMD_INFO, 0x00)
                .and_then(|r| gen2_parse_info_pid(&r))
                .and_then(gen2_mouse_name);
            Ok((
                BatteryInfo {
                    online: true,
                    percent: Some(pct),
                    voltage_percent: None,
                    charging: None,
                    voltage_mv: None,
                    device_addr: None,
                    detected_model: model,
                    raw_battery: Some(RawFrame::from_slice(&raw)),
                    raw_online: None,
                },
                model,
            ))
        }
        _ => Ok((
            BatteryInfo::offline(None, None, Some(RawFrame::from_slice(&raw))),
            None,
        )),
    }
}

// ---------------------------------------------------------------------------
// Public Dispatcher
// ---------------------------------------------------------------------------

pub fn poll_endpoint_devices(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    fetch_driver: bool,
) -> Vec<PolledSlot> {
    match classify_collection(coll) {
        Some(EggGeneration::Gen2Wireless4k) => {
            let (battery, model) = match read_gen2_battery(coll) {
                Ok(pair) => (Ok(pair.0), pair.1),
                Err(e) => (Err(e), None),
            };
            let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
                let info = DriverInfo {
                    detected_model: model,
                    egg_is_gen1_we: false,
                    ..DriverInfo::default()
                };
                let caps = write_capabilities(spec, &info);
                Some((info, caps))
            } else {
                None
            };
            vec![PolledSlot {
                device_index: 0xFF,
                canonical_key: Some(canonical_key_for_pid(spec.pid)),
                dynamic_name: model.map(str::to_string),
                battery,
                driver,
            }]
        }
        Some(EggGeneration::Gen1We) => {
            let battery = read_we_battery(coll, all_colls);
            let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
                let info = read_we_driver_info(coll, all_colls).unwrap_or(DriverInfo {
                    egg_is_gen1_we: true,
                    ..DriverInfo::default()
                });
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
        None => Vec::new(),
    }
}

pub fn read_battery(
    coll: &HidCollection,
    _spec: &DeviceSpec,
) -> Result<BatteryInfo, ProtocolError> {
    match classify_collection(coll) {
        Some(EggGeneration::Gen2Wireless4k) => read_gen2_battery(coll).map(|(b, _)| b),
        Some(EggGeneration::Gen1We) => read_we_battery(coll, &[]),
        None => Err(ProtocolError::Unsupported(
            "unmatched Endgame Gear collection",
        )),
    }
}

pub fn read_driver_info(
    coll: &HidCollection,
    _spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    match classify_collection(coll) {
        Some(EggGeneration::Gen2Wireless4k) => Ok(DriverInfo {
            egg_is_gen1_we: false,
            ..DriverInfo::default()
        }),
        Some(EggGeneration::Gen1We) => read_we_driver_info(coll, &[]),
        None => Err(ProtocolError::Unsupported(
            "unmatched Endgame Gear collection",
        )),
    }
}

/// Gen 1 WE-series is verified RW; Gen 2 4K wireless dongle stays strictly read-only (`ReadOnlySubmodel`).
pub fn write_capabilities(_spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if !info.egg_is_gen1_we {
        return WriteCaps {
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    WriteCaps {
        writable: true,
        can_edit_dpi: true,
        dpi_min: 50,
        dpi_max: 12_800,
        dpi_button_step: 50,
        dpi_fine_step: None,
        polling_rates: vec![125, 250, 500, 1000],
        lod_tenths_mm: vec![10, 20],
        sleep_secs: Vec::new(),
        debounce_presets_ms: Vec::new(),
        debounce_max_ms: 0,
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
    _spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if !info.egg_is_gen1_we {
        return Err(ProtocolError::Unsupported(
            "Endgame Gear 4K receiver is read-only in this release",
        ));
    }
    match param {
        WriteParam::ActiveDpiStage(stage) => {
            if !(1..=8).contains(&stage) {
                return Err(ProtocolError::InvalidParam(
                    "Endgame Gear WE DPI stage must be 1..=8",
                ));
            }
            let frame = we_build_write_eeprom(WE_OFF_ACTIVE_STAGE, &we_pack_scalar(stage - 1));
            Ok(PlannedWrite {
                summary: format!("Endgame Gear WE active DPI stage -> {stage}"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            if !(1..=8).contains(&stage) {
                return Err(ProtocolError::InvalidParam(
                    "Endgame Gear WE DPI stage must be 1..=8",
                ));
            }
            let aligned = align_dpi(dpi);
            let addr = WE_OFF_DPI_STAGES + u16::from(stage - 1) * 4;
            let frame = we_build_write_eeprom(addr, &we_pack_dpi_stage(aligned, aligned, 0));
            Ok(PlannedWrite {
                summary: format!("Endgame Gear WE stage {stage} DPI -> {aligned}"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            let div = match hz {
                1000 => 1u8,
                500 => 2,
                250 => 4,
                125 => 8,
                _ => {
                    return Err(ProtocolError::InvalidParam(
                        "Endgame Gear WE polling rate must be 125/250/500/1000 Hz",
                    ));
                }
            };
            let frame = we_build_write_eeprom(WE_OFF_RATE, &we_pack_scalar(div));
            Ok(PlannedWrite {
                summary: format!("Endgame Gear WE polling rate -> {hz} Hz"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            let code = match tenths {
                10 => 1u8,
                20 => 2,
                _ => {
                    return Err(ProtocolError::InvalidParam(
                        "Endgame Gear WE LOD supports 1.0 mm or 2.0 mm",
                    ));
                }
            };
            let frame = we_build_write_eeprom(WE_OFF_LOD, &we_pack_scalar(code));
            Ok(PlannedWrite {
                summary: format!("Endgame Gear WE LOD -> {}.0 mm", tenths / 10),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        _ => Err(ProtocolError::Unsupported(
            "parameter not supported by Endgame Gear WE protocol",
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
        _ => false,
    }
}

pub fn write_param_with_trace(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    if classify_collection(coll) != Some(EggGeneration::Gen1We) {
        return Err(ProtocolError::Unsupported(
            "Endgame Gear 4K receiver is read-only in this release",
        ));
    }
    let planned = plan_write(spec, info, param)?;
    let bat = read_we_battery(coll, all_colls)?;
    if !bat.online {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "Endgame Gear WE mouse is offline or asleep",
        });
    }
    let notify_coll = find_we_notify_col(coll, all_colls).ok_or(ProtocolError::WriteFailed {
        stage: "online",
        detail: "Endgame Gear WE notify channel FF01 not found",
    })?;
    let rx = HidHandle::open_read_only(notify_coll).or_else(|_| HidHandle::open_rw(notify_coll))?;
    let tx = HidHandle::open_feature(coll)?;

    let mut steps = Vec::with_capacity(planned.frames.len());
    for frame in &planned.frames {
        let mut req = [0u8; 17];
        req.copy_from_slice(&frame.as_slice()[..17]);
        let ack = we_transact(&tx, &rx, &req, 600, |r| {
            r.len() >= 3 && r[0] == WE_REPORT_NOTIFY && r[1] == WE_CMD_WRITE_EEPROM && r[2] == 0
        });
        let ack_matched = ack.is_some();
        let rx_frames = ack
            .map(|r| vec![(0u64, RawFrame::from_slice(&r))])
            .unwrap_or_default();
        steps.push(WriteTraceStep {
            tx: *frame,
            rx_frames,
            ack_matched,
            attempts: 1,
        });
    }
    drop(tx);
    drop(rx);

    let readback = read_we_driver_info(coll, all_colls)?;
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
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let trace = write_param_with_trace(coll, all_colls, spec, info, param)?;
    let Some(readback) = trace.readback_info else {
        return Err(ProtocolError::WriteFailed {
            stage: "readback",
            detail: "Endgame Gear WE readback unavailable",
        });
    };
    if !trace.readback_matched {
        return Err(ProtocolError::WriteFailed {
            stage: "mismatch",
            detail: "Endgame Gear WE hardware readback mismatch",
        });
    }
    Ok(readback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ConnectionMode, ProtocolKind, SensorKind};

    fn fake_coll(pid: u16, page: u16, usage: u16, feat_len: u16) -> HidCollection {
        HidCollection {
            path: String::new(),
            vid: VID_ENDGAME_GEAR,
            pid,
            version_number: 0,
            interface: None,
            usage_page: page,
            usage,
            input_len: 17,
            output_len: 17,
            feature_len: feat_len,
            product: String::new(),
            manufacturer: String::new(),
        }
    }

    #[test]
    fn isolates_shared_pid_1970_between_gen1_we_and_gen2_4k() {
        // Shared PID 0x1970 MUST classify strictly by Collection (FF01:0002 >=64B vs FF02:0002 >=17B)
        let gen2 = fake_coll(0x1970, 0xFF01, 0x0002, 64);
        let gen1 = fake_coll(0x1970, 0xFF02, 0x0002, 17);
        assert_eq!(
            classify_collection(&gen2),
            Some(EggGeneration::Gen2Wireless4k)
        );
        assert_eq!(classify_collection(&gen1), Some(EggGeneration::Gen1We));

        // Gen 2 4K battery + sleep codes (0x08 / 0x11) + mouse PID 0x0E decode
        let mut r = [0u8; 64];
        r[0] = GEN2_REPORT_ID;
        r[1] = GEN2_STATUS_OK;
        r[16] = 73;
        assert_eq!(gen2_parse_battery(&r), Some(Gen2Battery::Level(73)));
        r[1] = 0x08;
        assert_eq!(gen2_parse_battery(&r), Some(Gen2Battery::Asleep));
        r[1] = 0x11;
        assert_eq!(gen2_parse_battery(&r), Some(Gen2Battery::Asleep));

        let mut info_r = [0u8; 64];
        info_r[0] = GEN2_REPORT_ID;
        info_r[1] = GEN2_STATUS_OK;
        info_r[16..20].copy_from_slice(&[0x67, 0x33, 0x84, 0x19]);
        assert_eq!(
            gen2_parse_info_pid(&info_r).and_then(gen2_mouse_name),
            Some("Endgame Gear OP1w 4k v2")
        );

        // Gen 2 4K stays strictly read-only while Gen 1 WE plans valid checksummed EEPROM writes
        let spec = DeviceSpec {
            vid: VID_ENDGAME_GEAR,
            pid: 0x1970,
            default_name: "Endgame Gear",
            brand: Brand::EndgameGear,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::EndgameGear,
            default_sensor: SensorKind::Native,
        };
        let gen2_info = DriverInfo {
            egg_is_gen1_we: false,
            ..DriverInfo::default()
        };
        assert!(!write_capabilities(&spec, &gen2_info).writable);
        assert!(plan_write(&spec, &gen2_info, WriteParam::PollingRateHz(1000)).is_err());

        let gen1_info = DriverInfo {
            egg_is_gen1_we: true,
            ..DriverInfo::default()
        };
        assert!(write_capabilities(&spec, &gen1_info).writable);
        let plan = plan_write(
            &spec,
            &gen1_info,
            WriteParam::DpiStageValue { stage: 1, dpi: 800 },
        )
        .expect("Gen 1 WE DPI plan");
        let f = plan.frames[0].as_slice();
        assert_eq!(f.len(), 17);
        assert_eq!(f[0], 0x08);
        assert_eq!(f[1], WE_CMD_WRITE_EEPROM);
        let sum = f.iter().fold(0u8, |a, &b| a.wrapping_add(b));
        assert_eq!(sum, WE_CSUM_TARGET);
    }
}
