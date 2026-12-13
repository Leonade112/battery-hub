//! Razer (`VID 0x1532`) 91-byte Windows Feature Report protocol.
//!
//! Verified against documented Razer 90-byte HID protocol specifications:
//! - 91-byte Feature Report (`buf[0] = 0x00` Report ID, `buf[1..91]` = 90-byte Razer report):
//!   `[0]=status, [1]=tid, [2..4]=0, [5]=size, [6]=class, [7]=id, [8..88]=args, [88]=xor(body[2..88]), [89]=0`.
//! - Single-interface anti-fanout: `collection_matches` accepts ONLY `feature_len == 91`, and
//!   `collection_dedup_key` + `collection_priority` pick strictly 1 interface per physical USB device
//!   (`MI_00` priority 0, `MI_03` priority 1 — covers DeathAdder V4 Pro `1532:00F0` without fan-out!).
//! - Sleep/busy protection: status `0x01` (busy) re-reads without re-sending; `0x04` (timeout) or
//!   raw `0` while not charging returns `online = false` so BatteryHub preserves cached percentage.
//! - Safe write boundaries:
//!   - Only hardware-verified PIDs unlock writes; unverified PIDs remain `ReadOnlySubmodel`.
//!   - Polling rate writes are STRICTLY restricted to verified legacy `125 / 500 / 1000 Hz`
//!     (`0x00/0x05`: `0x08 / 0x02 / 0x01`); unverified 2K/4K/8K HyperPolling writes stay read-only!

use std::thread;
use std::time::Duration;

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PlannedWrite, ProtocolError, RawFrame, ReadOnlyNotice, WriteCaps,
    WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::DeviceSpec;

pub const RAZER_FEATURE_LEN: usize = 91;
pub const RAZER_BODY_LEN: usize = 90;

const STATUS_NEW: u8 = 0x00;
const STATUS_BUSY: u8 = 0x01;
const STATUS_OK: u8 = 0x02;
const STATUS_FAIL: u8 = 0x03;
const STATUS_TIMEOUT: u8 = 0x04;
const STATUS_UNSUPPORTED: u8 = 0x05;

const TID_1F: u8 = 0x1F;
const TID_3F: u8 = 0x3F;
const TID_FF: u8 = 0xFF;

const STORAGE_VARSTORE: u8 = 0x01;

// Razer (class, id) command pairs
const CLS_DEVICE: u8 = 0x00;
const CMD_GET_FW: u8 = 0x81;
const CMD_GET_POLLING_LEGACY: u8 = 0x85;
const CMD_SET_POLLING_LEGACY: u8 = 0x05;
const CMD_GET_POLLING_EXT: u8 = 0xC0;

const CLS_DPI: u8 = 0x04;
const CMD_GET_DPI: u8 = 0x85;
const CMD_SET_DPI: u8 = 0x05;
const CMD_GET_DPI_STAGES: u8 = 0x86;
const CMD_SET_DPI_STAGES: u8 = 0x06;

const CLS_POWER: u8 = 0x07;
const CMD_GET_BATTERY: u8 = 0x80;
const CMD_GET_SLEEP: u8 = 0x83;
const CMD_SET_SLEEP: u8 = 0x03;
const CMD_GET_CHARGING: u8 = 0x84;

const DPI_MIN: u32 = 100;
const DPI_STEP: u32 = 50;

/// Audited per-PID primary transaction ID from documented Razer HID protocol tables.
pub const fn preferred_transaction_id(pid: u16) -> u8 {
    match pid {
        0x0050 | 0x0059 | 0x005A | 0x005C | 0x0060 | 0x0064 | 0x0065 | 0x006E | 0x006F | 0x0070
        | 0x0071 | 0x0072 | 0x0073 | 0x007A | 0x007B | 0x007C | 0x007D | 0x0084 | 0x008C
        | 0x0098 => TID_3F,

        0x0062 | 0x006C | 0x0077 | 0x0080 | 0x0085 | 0x0086 | 0x0088 | 0x008D | 0x008F | 0x0090
        | 0x0094 | 0x0096 | 0x0099 | 0x009A | 0x009C | 0x009E | 0x009F | 0x00A1 | 0x00A4
        | 0x00A5 | 0x00A6 | 0x00A7 | 0x00A8 | 0x00AA | 0x00AB | 0x00AF | 0x00B0 | 0x00B2
        | 0x00B3 | 0x00B4 | 0x00B6 | 0x00B7 | 0x00B8 | 0x00B9 | 0x00BE | 0x00BF | 0x00C0
        | 0x00C1 | 0x00C2 | 0x00C3 | 0x00C4 | 0x00C5 | 0x00C7 | 0x00C8 | 0x00CB | 0x00CC
        | 0x00CD | 0x00D0 | 0x00D1 | 0x00D3 | 0x00D4 | 0x00D6 | 0x00D7 | 0x00DA | 0x00DB
        | 0x00DE | 0x00DF | 0x00E0 | 0x00E7 | 0x00E8 | 0x00EF | 0x00F0 => TID_1F,

        _ => TID_FF,
    }
}

/// Returns `true` only for Razer PIDs whose standard DPI / legacy 1K polling / sleep writes are
/// confirmed against real hardware in OpenMouse.
pub const fn is_verified_writable_pid(pid: u16) -> bool {
    matches!(
        pid,
        0x00A4 // Mouse Dock Pro
            | 0x00A5 | 0x00A6 // Viper V2 Pro
            | 0x00A7 | 0x00A8 | 0x00B4 // Naga V2 Pro / HyperSpeed
            | 0x00B6 | 0x00B7 // DeathAdder V3 Pro
            | 0x00B8 // Viper V3 HyperSpeed
            | 0x00C0 | 0x00C1 // Viper V3 Pro
    )
}

/// Sensor DPI ceiling by Razer generation.
pub const fn max_dpi_for_pid(pid: u16) -> u32 {
    match pid {
        0x00BE | 0x00BF | 0x00EF | 0x00F0 => 45_000,
        0x00C0 | 0x00C1 | 0x00CC | 0x00CD | 0x00D6 | 0x00D7 | 0x00DE | 0x00DF => 35_000,
        0x009E | 0x009F | 0x00A4..=0x00B8 | 0x00C2..=0x00C5 => 30_000,
        0x00DA | 0x00DB => 26_000,
        0x007A..=0x007D | 0x0086 | 0x0088 | 0x008F | 0x0090 => 20_000,
        0x0094 | 0x00B9 | 0x00D3 | 0x00D4 | 0x00E0 => 18_000,
        0x009C => 14_000,
        _ => 16_000,
    }
}

/// Computes the Razer byte-88 XOR CRC over `body[2..88]` (bytes 2 through 87 inclusive).
pub fn compute_crc(body: &[u8]) -> u8 {
    let end = body.len().min(88);
    let mut crc = 0u8;
    for &b in &body[2..end] {
        crc ^= b;
    }
    crc
}

/// Builds a 91-byte Windows Feature Report (`[0x00, 90B Razer body]`) with exact XOR CRC at byte 89
/// (`body[88]`).
pub fn build_feature_report(
    tid: u8,
    cmd_class: u8,
    cmd_id: u8,
    data_size: u8,
    args: &[u8],
) -> [u8; RAZER_FEATURE_LEN] {
    let mut buf = [0u8; RAZER_FEATURE_LEN];
    buf[0] = 0x00; // Windows Feature Report ID 0
    let body = &mut buf[1..];
    body[0] = STATUS_NEW;
    body[1] = tid;
    body[5] = data_size;
    body[6] = cmd_class;
    body[7] = cmd_id;
    let copy = args.len().min(80);
    body[8..8 + copy].copy_from_slice(&args[..copy]);
    body[88] = compute_crc(body);
    buf
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RazerReply {
    pub status: u8,
    pub tid: u8,
    pub data_size: u8,
    pub cmd_class: u8,
    pub cmd_id: u8,
    pub args: [u8; 80],
}

/// Validates and parses a 90- or 91-byte Razer Feature Report reply (checks byte-88 XOR CRC!).
pub fn parse_feature_reply(raw: &[u8]) -> Option<RazerReply> {
    let body = if raw.len() >= RAZER_FEATURE_LEN && raw[0] == 0x00 {
        &raw[1..RAZER_FEATURE_LEN]
    } else if raw.len() >= RAZER_BODY_LEN {
        &raw[..RAZER_BODY_LEN]
    } else {
        return None;
    };
    if compute_crc(body) != body[88] {
        return None;
    }
    let mut args = [0u8; 80];
    args.copy_from_slice(&body[8..88]);
    Some(RazerReply {
        status: body[0],
        tid: body[1],
        data_size: body[5],
        cmd_class: body[6],
        cmd_id: body[7],
        args,
    })
}

/// Decodes Razer battery byte (`0..=255` -> `0..=100%`) with rounded scaling.
pub const fn decode_battery_byte(raw: u8) -> u8 {
    let pct = ((raw as u16) * 100 + 127) / 255;
    if pct > 100 { 100 } else { pct as u8 }
}

/// Decodes legacy polling divisor (`1000 / div`): `0x08=125, 0x02=500, 0x01=1000`.
pub const fn decode_legacy_polling(div: u8) -> Option<u16> {
    match div {
        0x08 => Some(125),
        0x04 => Some(250),
        0x02 => Some(500),
        0x01 => Some(1000),
        _ => None,
    }
}

/// Encodes strictly verified legacy polling rates (`125 / 500 / 1000 Hz` -> `0x08 / 0x02 / 0x01`).
pub const fn encode_legacy_polling(hz: u16) -> Option<u8> {
    match hz {
        125 => Some(0x08),
        500 => Some(0x02),
        1000 => Some(0x01),
        _ => None,
    }
}

/// Decodes extended HyperPolling divisor (`8000 / div`, read-only display!).
pub const fn decode_extended_polling(div: u8) -> Option<u16> {
    let d = div as u16;
    if d == 0 || !8000u16.is_multiple_of(d) {
        return None;
    }
    let hz = 8000 / d;
    if matches!(hz, 125 | 250 | 500 | 1000 | 2000 | 4000 | 8000) {
        Some(hz)
    } else {
        None
    }
}

/// Sends one Razer 91B command on `tid`, polling `GetFeature` without re-sending while `status == 0x01` (busy).
fn razer_exchange(
    dev: &HidHandle,
    tid: u8,
    cmd_class: u8,
    cmd_id: u8,
    data_size: u8,
    args: &[u8],
) -> Result<(RazerReply, RawFrame), ProtocolError> {
    let tx = build_feature_report(tid, cmd_class, cmd_id, data_size, args);
    dev.set_feature(&tx)?;

    for attempt in 0..8u8 {
        let wait_ms = if attempt == 0 { 25 } else { 35 };
        thread::sleep(Duration::from_millis(wait_ms));
        let Ok(raw) = dev.get_feature(0) else {
            continue;
        };
        let Some(rep) = parse_feature_reply(&raw) else {
            continue;
        };
        if rep.cmd_class != cmd_class || rep.cmd_id != cmd_id {
            continue;
        }
        if rep.status == STATUS_BUSY || rep.status == STATUS_NEW {
            // Busy: re-read WITHOUT re-sending!
            continue;
        }
        return Ok((rep, RawFrame::from_slice(&raw)));
    }
    Err(ProtocolError::InvalidReply("Razer feature reply timed out"))
}

/// Candidate transaction IDs in priority order (audited PID default first, then fallbacks).
fn candidate_tids(pid: u16, hint: Option<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(4);
    if let Some(h) = hint {
        out.push(h);
    }
    let pref = preferred_transaction_id(pid);
    if !out.contains(&pref) {
        out.push(pref);
    }
    for t in [TID_1F, TID_3F, TID_FF] {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// Parses Razer battery (`0x07/0x80`) + optional charging (`0x07/0x84`) replies with sleep/0% guard.
pub fn build_battery_info(
    bat_rep: &RazerReply,
    chg_rep: Option<&RazerReply>,
    raw_bat: Option<RawFrame>,
) -> Result<BatteryInfo, ProtocolError> {
    match bat_rep.status {
        STATUS_TIMEOUT => return Ok(BatteryInfo::offline(None, None, raw_bat)),
        STATUS_OK => {}
        STATUS_FAIL | STATUS_UNSUPPORTED => {
            return Err(ProtocolError::InvalidReply("Razer battery command failed"));
        }
        _ => return Ok(BatteryInfo::offline(None, None, raw_bat)),
    }
    let charging = chg_rep
        .filter(|r| r.status == STATUS_OK)
        .map(|r| r.args[1] == 1)
        .unwrap_or(false);
    let raw_level = bat_rep.args[1];
    // Protect cache: sleeping/unlinked Razer wireless mice frequently return 0x00!
    if !charging && raw_level == 0 {
        return Ok(BatteryInfo::offline(None, None, raw_bat));
    }
    let pct = decode_battery_byte(raw_level);
    Ok(BatteryInfo {
        online: true,
        percent: Some(pct),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: raw_bat,
        raw_online: None,
    })
}

/// Lightweight battery (`0x07/0x80`) + charging (`0x07/0x84`) query on the single deduplicated 91B interface.
pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    let dev = HidHandle::open_feature(coll)?;
    let mut last_err = ProtocolError::InvalidReply("no Razer transaction ID answered");
    for tid in candidate_tids(spec.pid, None) {
        match razer_exchange(&dev, tid, CLS_POWER, CMD_GET_BATTERY, 0x02, &[0, 0]) {
            Ok((bat_rep, raw_bat)) => {
                if bat_rep.status == STATUS_TIMEOUT {
                    return Ok(BatteryInfo::offline(None, None, Some(raw_bat)));
                }
                if bat_rep.status != STATUS_OK {
                    continue;
                }
                let chg_rep = razer_exchange(&dev, tid, CLS_POWER, CMD_GET_CHARGING, 0x02, &[0, 0])
                    .ok()
                    .map(|(r, _)| r);
                return build_battery_info(&bat_rep, chg_rep.as_ref(), Some(raw_bat));
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Parses Razer DPI stage table (`0x04/0x86`, `size=0x26`) into `(active_stage_1based, stages)`.
pub fn parse_dpi_stages(args: &[u8]) -> Option<(u8, Vec<(u32, u32)>)> {
    if args.len() < 10 {
        return None;
    }
    let active = args[1];
    let count = usize::from(args[2]).clamp(1, 5);
    let mut stages = Vec::with_capacity(count);
    for i in 0..count {
        let off = 3 + i * 7;
        if off + 5 > args.len() {
            break;
        }
        let x = u32::from(u16::from_be_bytes([args[off + 1], args[off + 2]]));
        let y = u32::from(u16::from_be_bytes([args[off + 3], args[off + 4]]));
        if (100..=50_000).contains(&x) {
            stages.push((x, if (100..=50_000).contains(&y) { y } else { x }));
        }
    }
    if stages.is_empty() {
        return None;
    }
    let active_1 = active.clamp(1, stages.len() as u8);
    Some((active_1, stages))
}

/// Reads Razer firmware, DPI stages, polling rate (legacy or extended), and auto-sleep on demand.
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let dev = HidHandle::open_feature(coll)?;
    let mut info = DriverInfo::default();

    // Locate the answering transaction ID via lightweight firmware query `0x00/0x81`.
    let mut active_tid = None;
    for tid in candidate_tids(spec.pid, None) {
        if let Ok((rep, _)) = razer_exchange(&dev, tid, CLS_DEVICE, CMD_GET_FW, 0x02, &[])
            && rep.status == STATUS_OK
        {
            info.mouse_firmware = Some(format!("v{}.{:02}", rep.args[0], rep.args[1]));
            active_tid = Some(tid);
            break;
        }
    }
    let tid = active_tid.unwrap_or_else(|| preferred_transaction_id(spec.pid));
    info.razer_tid = Some(tid);

    // DPI stages (`0x04/0x86`) + active DPI (`0x04/0x85`)
    if let Ok((rep, _)) = razer_exchange(
        &dev,
        tid,
        CLS_DPI,
        CMD_GET_DPI_STAGES,
        0x26,
        &[STORAGE_VARSTORE],
    ) && rep.status == STATUS_OK
        && let Some((active_stage, pairs)) = parse_dpi_stages(&rep.args)
    {
        let x_list: Vec<u32> = pairs.iter().map(|(x, _)| *x).collect();
        info.active_dpi_stage = Some(active_stage);
        info.active_dpi = x_list.get(usize::from(active_stage - 1)).copied();
        info.dpi_stages = Some(x_list);
    } else if let Ok((rep, _)) =
        razer_exchange(&dev, tid, CLS_DPI, CMD_GET_DPI, 0x07, &[STORAGE_VARSTORE])
        && rep.status == STATUS_OK
    {
        let x = u32::from(u16::from_be_bytes([rep.args[1], rep.args[2]]));
        if (100..=50_000).contains(&x) {
            info.active_dpi = Some(x);
            info.active_dpi_stage = Some(1);
        }
    }

    // Polling rate: legacy `0x00/0x85` first; if unsupported (0x05), read extended `0x00/0xC0`.
    if let Ok((rep, _)) = razer_exchange(&dev, tid, CLS_DEVICE, CMD_GET_POLLING_LEGACY, 0x01, &[])
        && rep.status == STATUS_OK
        && let Some(hz) = decode_legacy_polling(rep.args[0])
    {
        info.polling_rate_hz = Some(hz);
        info.razer_polling_extended = false;
    } else if let Ok((rep, _)) =
        razer_exchange(&dev, tid, CLS_DEVICE, CMD_GET_POLLING_EXT, 0x02, &[0, 0])
        && rep.status == STATUS_OK
        && let Some(hz) = decode_extended_polling(rep.args[1])
    {
        info.polling_rate_hz = Some(hz);
        info.razer_polling_extended = true;
    }

    // Auto-sleep (`0x07/0x83`, big-endian seconds)
    if let Ok((rep, _)) = razer_exchange(&dev, tid, CLS_POWER, CMD_GET_SLEEP, 0x02, &[])
        && rep.status == STATUS_OK
    {
        let secs = u16::from_be_bytes([rep.args[0], rep.args[1]]);
        if (60..=3600).contains(&secs) {
            info.sleep_secs = Some(secs);
        }
    }

    Ok(info)
}

pub fn align_dpi(dpi: u32) -> u32 {
    let clamped = dpi.clamp(DPI_MIN, 45_000);
    ((clamped + 25) / DPI_STEP * DPI_STEP).clamp(DPI_MIN, 45_000)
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
    if !is_verified_writable_pid(spec.pid) {
        return WriteCaps {
            writable: false,
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    // Strict user requirement: only allow verified legacy `125 / 500 / 1000 Hz` writes;
    // keep extended HyperPolling (2K/4K/8K) strictly read-only!
    let polling_rates = if info.polling_rate_hz.is_some() && !info.razer_polling_extended {
        vec![125, 500, 1000]
    } else {
        Vec::new()
    };
    WriteCaps {
        writable: true,
        can_edit_dpi: info.active_dpi.is_some(),
        dpi_min: DPI_MIN,
        dpi_max: max_dpi_for_pid(spec.pid),
        dpi_button_step: DPI_STEP,
        dpi_fine_step: None,
        polling_rates,
        lod_tenths_mm: Vec::new(),
        sleep_secs: if info.sleep_secs.is_some() {
            vec![60, 180, 300, 600, 900]
        } else {
            Vec::new()
        },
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

fn build_dpi_stages_args(active_stage_1: u8, stages: &[u32]) -> [u8; 38] {
    let mut args = [0u8; 38];
    args[0] = STORAGE_VARSTORE;
    args[1] = active_stage_1;
    args[2] = stages.len().min(5) as u8;
    for (i, &dpi) in stages.iter().take(5).enumerate() {
        let off = 3 + i * 7;
        let [hi, lo] = (dpi as u16).to_be_bytes();
        args[off] = (i + 1) as u8;
        args[off + 1] = hi;
        args[off + 2] = lo;
        args[off + 3] = hi;
        args[off + 4] = lo;
    }
    args
}

pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if !is_verified_writable_pid(spec.pid) {
        return Err(ProtocolError::Unsupported(
            "this Razer model is read-only pending hardware verification",
        ));
    }
    let tid = info
        .razer_tid
        .unwrap_or_else(|| preferred_transaction_id(spec.pid));
    let max_dpi = max_dpi_for_pid(spec.pid);

    match param {
        WriteParam::ActiveDpiStage(stage) => {
            let stages = info
                .dpi_stages
                .as_ref()
                .ok_or(ProtocolError::Unsupported("DPI stage table unavailable"))?;
            if stage < 1 || usize::from(stage) > stages.len() {
                return Err(ProtocolError::InvalidParam("Razer DPI stage out of range"));
            }
            let args = build_dpi_stages_args(stage, stages);
            let f_stages = build_feature_report(tid, CLS_DPI, CMD_SET_DPI_STAGES, 0x26, &args);
            let target_dpi = stages[usize::from(stage - 1)] as u16;
            let [hi, lo] = target_dpi.to_be_bytes();
            let f_live = build_feature_report(
                tid,
                CLS_DPI,
                CMD_SET_DPI,
                0x07,
                &[STORAGE_VARSTORE, hi, lo, hi, lo, 0, 0],
            );
            Ok(PlannedWrite {
                summary: format!("Razer Active DPI Stage -> {stage} ({target_dpi} DPI)"),
                frames: vec![
                    RawFrame::from_slice(&f_stages),
                    RawFrame::from_slice(&f_live),
                ],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            let aligned = align_dpi(dpi).min(max_dpi);
            let mut stages = info.dpi_stages.clone().unwrap_or_else(|| vec![aligned]);
            let stage_idx = stage.clamp(1, stages.len() as u8);
            stages[usize::from(stage_idx - 1)] = aligned;
            let args = build_dpi_stages_args(info.active_dpi_stage.unwrap_or(stage_idx), &stages);
            let f_stages = build_feature_report(tid, CLS_DPI, CMD_SET_DPI_STAGES, 0x26, &args);
            let [hi, lo] = (aligned as u16).to_be_bytes();
            let f_live = build_feature_report(
                tid,
                CLS_DPI,
                CMD_SET_DPI,
                0x07,
                &[STORAGE_VARSTORE, hi, lo, hi, lo, 0, 0],
            );
            Ok(PlannedWrite {
                summary: format!("Razer Stage {stage_idx} DPI -> {aligned}"),
                frames: vec![
                    RawFrame::from_slice(&f_stages),
                    RawFrame::from_slice(&f_live),
                ],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            if info.razer_polling_extended {
                return Err(ProtocolError::Unsupported(
                    "Razer HyperPolling extended rates (>1000 Hz) stay read-only",
                ));
            }
            let div = encode_legacy_polling(hz).ok_or(ProtocolError::InvalidParam(
                "Razer legacy polling write supports strictly 125 / 500 / 1000 Hz",
            ))?;
            let f = build_feature_report(tid, CLS_DEVICE, CMD_SET_POLLING_LEGACY, 0x01, &[div]);
            Ok(PlannedWrite {
                summary: format!("Razer Legacy Polling Rate -> {hz} Hz (div 0x{div:02X})"),
                frames: vec![RawFrame::from_slice(&f)],
                needs_reconnect_delay: true,
            })
        }
        WriteParam::SleepSecs(secs) => {
            if !(60..=900).contains(&secs) {
                return Err(ProtocolError::InvalidParam("Razer sleep must be 60..=900s"));
            }
            let [hi, lo] = secs.to_be_bytes();
            let f = build_feature_report(tid, CLS_POWER, CMD_SET_SLEEP, 0x02, &[hi, lo]);
            Ok(PlannedWrite {
                summary: format!("Razer Auto Sleep -> {secs}s"),
                frames: vec![RawFrame::from_slice(&f)],
                needs_reconnect_delay: false,
            })
        }
        _ => Err(ProtocolError::Unsupported(
            "parameter not writable on Razer",
        )),
    }
}

pub fn write_param_and_readback(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let report = write_param_with_trace(coll, spec, info, param)?;
    if report.ack_error.is_some() {
        return Err(ProtocolError::WriteFailed {
            stage: "ack",
            detail: "Razer command rejected or timed out",
        });
    }
    report.readback_info.ok_or(ProtocolError::WriteFailed {
        stage: "readback",
        detail: "Razer readback failed",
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
        let mut rx_frames = Vec::new();
        let mut matched = false;
        for attempt in 1..=6u8 {
            thread::sleep(Duration::from_millis(35));
            if let Ok(raw) = dev.get_feature(0) {
                rx_frames.push((u64::from(attempt) * 35, RawFrame::from_slice(&raw)));
                if let Some(rep) = parse_feature_reply(&raw) {
                    if rep.status == STATUS_BUSY || rep.status == STATUS_NEW {
                        continue;
                    }
                    matched = rep.status == STATUS_OK;
                    if !matched {
                        ack_error = Some(format!("Razer status 0x{:02X}", rep.status));
                    }
                    break;
                }
            }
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
    use crate::protocol::{collection_dedup_key, collection_matches, collection_priority};
    use crate::registry::{Brand, ConnectionMode, ProtocolKind, SensorKind, VID_RAZER};

    fn dummy_coll(pid: u16, iface: Option<u8>, feature_len: u16, path: &str) -> HidCollection {
        HidCollection {
            path: path.to_string(),
            vid: VID_RAZER,
            pid,
            version_number: 0,
            interface: iface,
            usage_page: 0x000C,
            usage: 0x0001,
            input_len: 0,
            output_len: 0,
            feature_len,
            product: "Razer".into(),
            manufacturer: "Razer".into(),
        }
    }

    #[test]
    fn razer_crc_single_interface_anti_fanout_and_sleep_guard() {
        // Build 91B battery query and verify byte 89 (body[88]) XOR CRC
        let tx = build_feature_report(TID_1F, CLS_POWER, CMD_GET_BATTERY, 0x02, &[0, 0]);
        assert_eq!(tx.len(), 91);
        assert_eq!(tx[0], 0x00);
        // CRC = 0x02 ^ 0x07 ^ 0x80 = 0x85
        assert_eq!(tx[89], 0x85);

        // Parse OK battery reply (raw 0x80 = 128 -> ~50%)
        let mut rx = build_feature_report(TID_1F, CLS_POWER, CMD_GET_BATTERY, 0x02, &[0x00, 0x80]);
        rx[1] = STATUS_OK;
        let rep = parse_feature_reply(&rx).unwrap();
        let bat = build_battery_info(&rep, None, None).unwrap();
        assert!(bat.online);
        assert_eq!(bat.percent, Some(50));

        // Sleeping timeout (0x04) or raw 0 while discharging MUST stay offline (NEVER 0%!)
        let mut rx_timeout = rx;
        rx_timeout[1] = STATUS_TIMEOUT;
        let rep_to = parse_feature_reply(&rx_timeout).unwrap();
        assert!(!build_battery_info(&rep_to, None, None).unwrap().online);

        let mut rx_zero =
            build_feature_report(TID_1F, CLS_POWER, CMD_GET_BATTERY, 0x02, &[0x00, 0x00]);
        rx_zero[1] = STATUS_OK;
        let rep_zero = parse_feature_reply(&rx_zero).unwrap();
        assert!(!build_battery_info(&rep_zero, None, None).unwrap().online);

        // Single-interface anti-fanout: MI_00 wins over MI_03 when both expose 91B;
        // MI_03 still matches DeathAdder V4 Pro (0x00F0) when MI_00 has feature_len=0!
        let dav4_spec = DeviceSpec {
            vid: VID_RAZER,
            pid: 0x00F0,
            default_name: "Razer DeathAdder V4 Pro CF",
            brand: Brand::Razer,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Razer,
            default_sensor: SensorKind::Native,
        };
        let c_mi0 = dummy_coll(0x00F0, Some(0), 91, r"\\?\hid#vid_1532&pid_00f0&mi_00#a");
        let c_mi3 = dummy_coll(0x00F0, Some(3), 91, r"\\?\hid#vid_1532&pid_00f0&mi_03#b");
        let c_bad = dummy_coll(0x00F0, Some(1), 65, r"\\?\hid#vid_1532&pid_00f0&mi_01#c");
        assert!(collection_matches(&c_mi0, &dav4_spec));
        assert!(collection_matches(&c_mi3, &dav4_spec));
        assert!(!collection_matches(&c_bad, &dav4_spec));
        assert!(collection_priority(&c_mi0, &dav4_spec) < collection_priority(&c_mi3, &dav4_spec));
        // Identical dedup key guarantees ZERO fan-out!
        assert_eq!(
            collection_dedup_key(&c_mi0, &dav4_spec),
            collection_dedup_key(&c_mi3, &dav4_spec)
        );
    }

    #[test]
    fn razer_polling_write_strictly_caps_to_verified_125_500_1000() {
        let v3p_spec = DeviceSpec {
            vid: VID_RAZER,
            pid: 0x00B7,
            default_name: "Razer DeathAdder V3 Pro",
            brand: Brand::Razer,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Razer,
            default_sensor: SensorKind::Native,
        };
        let legacy_info = DriverInfo {
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200]),
            polling_rate_hz: Some(1000),
            sleep_secs: Some(300),
            razer_tid: Some(TID_1F),
            razer_polling_extended: false,
            ..Default::default()
        };
        let caps = write_capabilities(&v3p_spec, &legacy_info);
        assert_eq!(caps.polling_rates, vec![125, 500, 1000]);
        let p500 = plan_write(&v3p_spec, &legacy_info, WriteParam::PollingRateHz(500)).unwrap();
        assert_eq!(p500.frames[0].as_slice()[1 + 8], 0x02);
        assert!(plan_write(&v3p_spec, &legacy_info, WriteParam::PollingRateHz(4000)).is_err());

        // Extended HyperPolling device keeps polling strictly read-only
        let mut ext_info = legacy_info.clone();
        ext_info.razer_polling_extended = true;
        ext_info.polling_rate_hz = Some(4000);
        assert!(
            write_capabilities(&v3p_spec, &ext_info)
                .polling_rates
                .is_empty()
        );
        assert!(plan_write(&v3p_spec, &ext_info, WriteParam::PollingRateHz(1000)).is_err());
    }
}
