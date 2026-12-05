//! CompX / Nordic 52833/52840 17-byte Report 0x08 protocol (`FF02:0002`).
//!
//! Shared by:
//! - Pulsar Bibimbap (`cMouse`, VID `0x3710`): TenZ 2.0 (XS-2/3955), X2H CrazyLight (XS-1/x1), etc.
//! - ATK F1 V2 (`VID 0x373B`): F1 Ultimate 2.0 / Extreme 2.0 / Ultra Max 2.0 / Leviatan 2.0 / 2.0+
//! - Scyrox CompX revision (`VID 0x3554`): V8s (`F517`/`F515`, 3955) & V8/V6 (`F5F7`/`F5F6`, 3950)
//!
//! Frame layout (17 bytes, Report ID `0x08` included):
//!   `[0]`      = `0x08` (Report ID)
//!   `[1]`      = Command (`0x01` handshake, `0x03` online, `0x04` battery, `0x08` read flash,
//!                `0x0E` active profile, `0x10` ReadCIDMID, `0x12` mouse FW, `0x1D` dongle FW)
//!   `[2]`      = Status (`0x00` = OK on replies)
//!   `[3..5]`   = Flash address big-endian (`cmd 0x08`)
//!   `[5]`      = Data length (`0..=10`)
//!   `[6..16]`  = Payload (10 bytes)
//!   `[16]`     = Checksum = `(0x55 - sum(bytes[0..16])) & 0xFF`

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{BatteryInfo, DriverInfo, ProtocolError, RawFrame};
use crate::registry::{Brand, ConnectionMode, DeviceSpec, SensorKind, refine_compx_identity};

const REPORT_ID: u8 = 0x08;
const FRAME_LEN: usize = 17;
const CHECKSUM_TARGET: u8 = 0x55;
const REPLY_TIMEOUT_MS: u64 = 450;

const CMD_HANDSHAKE: u8 = 0x01;
const CMD_ONLINE: u8 = 0x03;
const CMD_BATTERY: u8 = 0x04;
const CMD_READ_FLASH: u8 = 0x08;
const CMD_ACTIVE_PROFILE: u8 = 0x0E;
const CMD_READ_CID_MID: u8 = 0x10;
const CMD_MOUSE_FW: u8 = 0x12;
const CMD_DONGLE_FW: u8 = 0x1D;

const FLASH_SYSTEM: u16 = 0x0000; // 6B: polling rate, dpi count, active dpi stage
const FLASH_LOD: u16 = 0x000A; // 2B: lift-off distance code + seal
const FLASH_DPI_LEGACY: u16 = 0x000C; // 4B per stage
const FLASH_DPI_3955: u16 = 0x1B00; // 6B per stage (XS-2 / PAW3955 / PAW3955Master)
const FLASH_ADVANCED: u16 = 0x00A9; // 10B: debounce, motion_sync, sleep(0xAD), angle_snap, ripple
const FLASH_SLEEP_ALT: u16 = 0x00B7; // 2B: secondary / Nordic Pulsar sleep timer (10s units)

/// Computes the CompX `0x55` complement checksum over `bytes[0..16]`.
pub fn checksum(bytes_0_to_15: &[u8]) -> u8 {
    bytes_0_to_15
        .iter()
        .fold(CHECKSUM_TARGET, |acc, &b| acc.wrapping_sub(b))
}

/// Validates a 17-byte CompX frame: Report ID `0x08`, matching command, and sum mod 256 == `0x55`.
pub fn is_valid_reply(frame: &[u8], expected_cmd: u8) -> bool {
    if frame.len() < FRAME_LEN || frame[0] != REPORT_ID || frame[1] != expected_cmd {
        return false;
    }
    let total = frame[..FRAME_LEN]
        .iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b));
    total == CHECKSUM_TARGET
}

/// Builds a 17-byte CompX command frame.
pub fn build_frame(cmd: u8, addr: u16, data_len: u8, payload: &[u8]) -> [u8; FRAME_LEN] {
    let mut buf = [0u8; FRAME_LEN];
    buf[0] = REPORT_ID;
    buf[1] = cmd;
    buf[3] = (addr >> 8) as u8;
    buf[4] = (addr & 0xFF) as u8;
    buf[5] = data_len;
    let copy_len = payload.len().min(10);
    buf[6..6 + copy_len].copy_from_slice(&payload[..copy_len]);
    buf[16] = checksum(&buf[..16]);
    buf
}

fn build_simple(cmd: u8) -> [u8; FRAME_LEN] {
    build_frame(cmd, 0, 0, &[])
}

fn build_handshake() -> [u8; FRAME_LEN] {
    // Fixed 4-byte opaque token + 4 zeros, length = 8 (same as OpenMouse Scyrox/Pulsar handshake).
    build_frame(CMD_HANDSHAKE, 0, 8, &[0x4F, 0x4D, 0x53, 0x01, 0, 0, 0, 0])
}

/// Official Pulsar Bibimbap (`bbb.pulsar.gg/cMouse/js/app.3c0ec370.js`) / CompX WebHID
/// 21-point 4.2V voltage-to-percent table (`0%, 5%, 10%, ..., 100%`).
pub const BIBIMBAP_VOLTAGE_TABLE: [u16; 21] = [
    3050, 3420, 3480, 3540, 3600, 3660, 3720, 3760, 3800, 3840, 3880, 3920, 3940, 3960, 3980, 4000,
    4020, 4040, 4060, 4080, 4110,
];

/// Replicates Bibimbap `P(voltage_mv, charging)` from `bbb.pulsar.gg/cMouse/js/app.3c0ec370.js`.
///
/// Notes verified directly from the official JS bundle:
/// - Above/at `4110 mV`: returns `99` while charging, `100` on battery.
///   (Official JS wrote `e > 4110` + `e < b[n]`, leaving exact `4110 mV` unhandled -> `0%`;
///   we fix that boundary here with `>= 4110`.)
/// - Below `4110 mV`: piecewise-linear 5% interpolation between adjacent entries,
///   then bumps exact `0 -> 1` and `15 -> 16`, rounded to nearest integer.
pub fn bibimbap_voltage_to_percent(voltage_mv: u16, charging: bool) -> u8 {
    let top = BIBIMBAP_VOLTAGE_TABLE[BIBIMBAP_VOLTAGE_TABLE.len() - 1];
    if voltage_mv >= top {
        return if charging { 99 } else { 100 };
    }
    let Some(idx) = BIBIMBAP_VOLTAGE_TABLE.iter().position(|&v| voltage_mv < v) else {
        return if charging { 99 } else { 100 };
    };
    let mut pct = if idx == 0 {
        0.0
    } else {
        let lo = f64::from(BIBIMBAP_VOLTAGE_TABLE[idx - 1]);
        let hi = f64::from(BIBIMBAP_VOLTAGE_TABLE[idx]);
        let step = (hi - lo) / 5.0;
        (f64::from(voltage_mv) - lo) / step + 5.0 * ((idx - 1) as f64)
    };
    if pct == 0.0 || pct == 15.0 {
        pct += 1.0;
    }
    pct.round().clamp(0.0, 100.0) as u8
}

/// Parses `cmd 0x03` online status reply -> `(online, device_addr)`.
/// `device_addr` matches Bibimbap `Ut.addr = [Tt[8], Tt[7], Tt[6]]` = `[frame[9], frame[8], frame[7]]`,
/// used to form `localStorage["bat_xxxxxx"]`.
pub fn parse_online_with_addr(frame: &[u8]) -> Option<(bool, [u8; 3])> {
    if !is_valid_reply(frame, CMD_ONLINE) || frame[2] != 0 || frame[6] > 1 {
        return None;
    }
    Some((frame[6] == 1, [frame[9], frame[8], frame[7]]))
}

/// Parses `cmd 0x03` online status reply (`Some(true)` = linked, `Some(false)` = asleep/unlinked).
pub fn parse_online(frame: &[u8]) -> Option<bool> {
    parse_online_with_addr(frame).map(|(online, _)| online)
}

/// Parses `cmd 0x04` battery reply -> `(percent, charging, voltage_mv)`.
pub fn parse_battery(frame: &[u8]) -> Option<(u8, bool, Option<u16>)> {
    if !is_valid_reply(frame, CMD_BATTERY) || frame[2] != 0 || frame[6] > 100 || frame[7] > 1 {
        return None;
    }
    let raw_mv = u16::from_be_bytes([frame[8], frame[9]]);
    let voltage_mv = (2500..=5000).contains(&raw_mv).then_some(raw_mv);
    Some((frame[6], frame[7] == 1, voltage_mv))
}

/// Decodes a CompX polling rate code byte into Hz.
pub fn decode_polling_rate(code: u8) -> Option<u16> {
    match code {
        0x08 => Some(125),
        0x04 => Some(250),
        0x02 => Some(500),
        0x01 => Some(1000),
        0x10 => Some(2000),
        0x20 => Some(4000),
        0x40 => Some(8000),
        _ => None,
    }
}

/// Validates a `(value, seal)` pair where `(value + seal) & 0xFF == 0x55`.
fn unpack_sealed_byte(pair: &[u8]) -> Option<u8> {
    if pair.len() < 2 {
        return None;
    }
    (pair[0].wrapping_add(pair[1]) == CHECKSUM_TARGET).then_some(pair[0])
}

/// Decodes one DPI stage record according to the mouse's sensor codec.
pub fn decode_dpi_stage(sensor: SensorKind, data: &[u8]) -> Option<u32> {
    match sensor {
        // 6-byte little-endian `DPI - 1` records at flash 0x1B00 (XS-2 / PAW3955 / PAW3955Master)
        SensorKind::Pulsar3955 | SensorKind::Scyrox3955 | SensorKind::AtkPaw3955Master => {
            if data.len() < 6 {
                return None;
            }
            let sum = data[..6].iter().fold(0u8, |a, &b| a.wrapping_add(b));
            if sum != CHECKSUM_TARGET {
                return None;
            }
            let raw = u32::from(u16::from_le_bytes([data[0], data[1]]));
            let flag_x = data[4] & 0x0F;
            let code = raw | (u32::from((flag_x >> 2) & 0x03) << 16);
            let mut dpi = code + 1;
            if sensor == SensorKind::AtkPaw3955Master {
                if (flag_x & 0x01) != 0 {
                    dpi *= 2;
                }
            } else {
                if (flag_x & 0x02) != 0 {
                    dpi *= 2;
                }
                if (flag_x & 0x01) != 0 {
                    dpi *= 2;
                }
            }
            (10..=100_000).contains(&dpi).then_some(dpi)
        }
        // 4-byte 10/50/100 multi-range DPI at flash 0x000C (Pulsar XS-1 & ATK PAW3950Ultra)
        SensorKind::PulsarX1 | SensorKind::AtkUltra => {
            if data.len() < 4 {
                return None;
            }
            let sum = data[..4].iter().fold(0u8, |a, &b| a.wrapping_add(b));
            if sum != CHECKSUM_TARGET {
                return None;
            }
            let nibble = data[2] & 0x0F;
            let code = (u32::from((nibble >> 2) & 0x03) << 8) | u32::from(data[0]);
            let base = if (nibble & 0x02) != 0 {
                10_050 + code * 50
            } else {
                (code + 1) * 10
            };
            let dpi = if (nibble & 0x01) != 0 { base * 2 } else { base };
            (10..=50_000).contains(&dpi).then_some(dpi)
        }
        // 4-byte 50-DPI step records at flash 0x000C (PAW3395 / PAW3950 / Scyrox V8/V6)
        SensorKind::Pulsar3950 | SensorKind::Scyrox3950 | SensorKind::AtkStep50 => {
            if data.len() < 4 {
                return None;
            }
            let sum = data[..4].iter().fold(0u8, |a, &b| a.wrapping_add(b));
            if sum != CHECKSUM_TARGET {
                return None;
            }
            let nibble = data[2] & 0x0F;
            let code = (u32::from((nibble >> 2) & 0x03) << 8) | u32::from(data[0]);
            let mut dpi = (code + 1) * 50;
            if (nibble & 0x01) != 0 {
                dpi *= 2;
            }
            if (nibble & 0x02) != 0 && sensor != SensorKind::AtkStep50 {
                dpi *= 2;
            }
            (50..=60_000).contains(&dpi).then_some(dpi)
        }
        SensorKind::Native => None,
    }
}

/// Decodes lift-off distance (LOD) code byte into millimetres for the given sensor.
pub fn decode_lod_mm(sensor: SensorKind, code: u8) -> Option<f32> {
    match sensor {
        SensorKind::PulsarX1 | SensorKind::Pulsar3950 | SensorKind::Scyrox3950 => match code {
            0x03 => Some(0.7),
            0x01 => Some(1.0),
            0x02 => Some(2.0),
            _ => None,
        },
        SensorKind::Pulsar3955
        | SensorKind::AtkUltra
        | SensorKind::AtkPaw3955Master
        | SensorKind::AtkStep50 => {
            if (1..=11).contains(&code) {
                Some((f32::from(code) + 6.0) / 10.0)
            } else {
                None
            }
        }
        SensorKind::Scyrox3955 => match code {
            1 => Some(0.7),
            2 => Some(0.9),
            3 => Some(1.2),
            4 => Some(1.4),
            5 => Some(1.6),
            _ => None,
        },
        SensorKind::Native => None,
    }
}

fn send_and_match<T>(
    dev: &HidHandle,
    req: &[u8; FRAME_LEN],
    mut parse: impl FnMut(&[u8]) -> Option<T>,
) -> Option<T> {
    dev.transact(req, REPLY_TIMEOUT_MS, |frame| {
        if frame.len() >= FRAME_LEN && &frame[..FRAME_LEN] == req {
            return None; // Ignore echoed request.
        }
        parse(frame)
    })
    .ok()
}

fn read_flash(dev: &HidHandle, addr: u16, len: u8) -> Option<Vec<u8>> {
    let req = build_frame(CMD_READ_FLASH, addr, len, &[]);
    let hi = (addr >> 8) as u8;
    let lo = (addr & 0xFF) as u8;
    send_and_match(dev, &req, |frame| {
        if !is_valid_reply(frame, CMD_READ_FLASH) || frame[2] != 0 {
            return None;
        }
        if frame[3] != hi || frame[4] != lo || frame[5] < len {
            return None;
        }
        Some(frame[6..6 + usize::from(len)].to_vec())
    })
}

fn query_cid_mid(dev: &HidHandle) -> Option<(u8, u8)> {
    // 1. Prefer `cmd 0x10` (ReadCIDMID) used by Pulsar Bibimbap & ATK HUB.
    let cidmid_req = build_simple(CMD_READ_CID_MID);
    if let Some(pair) = send_and_match(dev, &cidmid_req, |frame| {
        if is_valid_reply(frame, CMD_READ_CID_MID)
            && frame[2] == 0
            && frame[5] >= 2
            && (frame[6] != 0 || frame[7] != 0)
        {
            Some((frame[6], frame[7]))
        } else {
            None
        }
    }) {
        return Some(pair);
    }

    // 2. Fallback to `cmd 0x01` (Handshake) used by Scyrox 3554 & older Pulsar Nordic firmware.
    let hs_req = build_handshake();
    send_and_match(dev, &hs_req, |frame| {
        if is_valid_reply(frame, CMD_HANDSHAKE)
            && frame[2] == 0
            && (frame[10] != 0 || frame[11] != 0)
        {
            Some((frame[10], frame[11]))
        } else {
            None
        }
    })
}

fn query_version(dev: &HidHandle, cmd: u8) -> Option<String> {
    let req = build_simple(cmd);
    send_and_match(dev, &req, |frame| {
        if is_valid_reply(frame, cmd) && frame[2] == 0 && frame[5] >= 2 {
            // Packed BCD bytes: e.g. `03 05` -> `v3.05`, `02 18` -> `v2.18`.
            Some(format!("v{:x}.{:02x}", frame[6], frame[7]))
        } else {
            None
        }
    })
}

/// Lightweight battery + charging query ONLY (at most 2 short 17-byte commands: `0x03` + `0x04`).
/// Opens and immediately closes its own Win32 HID handle.
pub fn read_battery(
    coll: &HidCollection,
    _spec: &DeviceSpec,
) -> Result<BatteryInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;

    let online_req = build_simple(CMD_ONLINE);
    let online_res = send_and_match(&dev, &online_req, |frame| {
        parse_online_with_addr(frame)
            .map(|(on, addr)| (on, addr, RawFrame::from_slice(&frame[..FRAME_LEN])))
    });
    let (online, device_addr, raw_online) = match online_res {
        Some((on, addr, raw)) => (Some(on), Some(addr), Some(raw)),
        None => (None, None, None),
    };
    if online == Some(false) {
        return Ok(BatteryInfo::offline(device_addr, raw_online, None));
    }

    let bat_req = build_simple(CMD_BATTERY);
    match send_and_match(&dev, &bat_req, |frame| {
        parse_battery(frame).map(|parsed| (parsed, RawFrame::from_slice(&frame[..FRAME_LEN])))
    }) {
        Some(((percent, charging, voltage_mv), raw_bat)) => {
            let voltage_percent = voltage_mv.map(|mv| bibimbap_voltage_to_percent(mv, charging));
            Ok(BatteryInfo {
                online: true,
                percent: Some(percent),
                voltage_percent,
                charging: Some(charging),
                voltage_mv,
                device_addr,
                detected_model: None,
                raw_battery: Some(raw_bat),
                raw_online,
            })
        }
        None if online == Some(true) => Ok(BatteryInfo::offline(device_addr, raw_online, None)),
        None => Err(ProtocolError::InvalidReply(
            "no valid CompX 17B battery response",
        )),
    }
}

/// Full driver parameter query (model CID/MID, firmware, profile, polling rate, DPI, LOD, sleep, debounce).
/// Opens and immediately closes its own Win32 HID handle.
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;
    let mut info = DriverInfo::default();

    // Check online status first so we do not spam flash reads to a sleeping wireless mouse.
    let online_req = build_simple(CMD_ONLINE);
    if send_and_match(&dev, &online_req, parse_online) == Some(false) {
        return Ok(info);
    }

    // 1. Identify exact model & sensor codec via CID/MID.
    let mut sensor = spec.default_sensor;
    if let Some((cid, mid)) = query_cid_mid(&dev)
        && let Some((model_name, refined_sensor)) = refine_compx_identity(spec.brand, cid, mid)
    {
        info.detected_model = Some(model_name);
        sensor = refined_sensor;
    }

    // 2. Firmware versions and active profile.
    info.mouse_firmware = query_version(&dev, CMD_MOUSE_FW);
    if spec.connection == ConnectionMode::Wireless {
        info.dongle_firmware = query_version(&dev, CMD_DONGLE_FW);
    }
    let profile_req = build_simple(CMD_ACTIVE_PROFILE);
    info.active_profile = send_and_match(&dev, &profile_req, |frame| {
        if is_valid_reply(frame, CMD_ACTIVE_PROFILE) && frame[2] == 0 && frame[6] < 8 {
            Some(frame[6] + 1)
        } else {
            None
        }
    });

    // 3. System row (`0x0000`, 6B): polling rate, DPI stage count, active DPI stage.
    if let Some(sys) = read_flash(&dev, FLASH_SYSTEM, 6) {
        if let Some(rate_code) = unpack_sealed_byte(&sys[0..2]) {
            info.polling_rate_hz = decode_polling_rate(rate_code);
        }
        let stage_count = unpack_sealed_byte(&sys[2..4]).filter(|&c| (1..=8).contains(&c));
        let active_idx = unpack_sealed_byte(&sys[4..6]);

        if let (Some(count), Some(active)) = (stage_count, active_idx)
            && active < count
        {
            info.active_dpi_stage = Some(active + 1);
            let wide = matches!(
                sensor,
                SensorKind::Pulsar3955 | SensorKind::Scyrox3955 | SensorKind::AtkPaw3955Master
            );
            let (base_addr, rec_len): (u16, u8) = if wide {
                (FLASH_DPI_3955, 6)
            } else {
                (FLASH_DPI_LEGACY, 4)
            };

            let mut stages = Vec::with_capacity(usize::from(count));
            for idx in 0..count {
                let addr = base_addr + u16::from(idx) * u16::from(rec_len);
                if let Some(raw) = read_flash(&dev, addr, rec_len)
                    && let Some(dpi) = decode_dpi_stage(sensor, &raw)
                {
                    stages.push(dpi);
                }
            }
            if stages.len() == usize::from(count) {
                info.active_dpi = stages.get(usize::from(active)).copied();
                info.dpi_stages = Some(stages);
            }
        }
    }

    // 4. Lift-off distance (`0x000A`, 2B).
    if let Some(lod_raw) = read_flash(&dev, FLASH_LOD, 2)
        && let Some(code) = unpack_sealed_byte(&lod_raw)
    {
        info.lod_mm = decode_lod_mm(sensor, code);
    }

    // 5. Advanced row (`0x00A9`, 10B): debounce, motion sync, sleep (10s units), angle snap, ripple.
    let mut sleep_primary = None;
    if let Some(adv) = read_flash(&dev, FLASH_ADVANCED, 10) {
        info.debounce_ms = unpack_sealed_byte(&adv[0..2]);
        info.motion_sync = unpack_sealed_byte(&adv[2..4])
            .filter(|&v| v <= 1)
            .map(|v| v == 1);
        sleep_primary = unpack_sealed_byte(&adv[4..6]).filter(|&v| v > 0);
        info.angle_snapping = unpack_sealed_byte(&adv[6..8])
            .filter(|&v| v <= 1)
            .map(|v| v == 1);
        info.ripple_control = unpack_sealed_byte(&adv[8..10])
            .filter(|&v| v <= 1)
            .map(|v| v == 1);
    }

    // Secondary sleep register `0x00B7` (authoritative on Pulsar Nordic, mirrored on CrazyLight & Scyrox).
    let sleep_alt = read_flash(&dev, FLASH_SLEEP_ALT, 2)
        .and_then(|b| unpack_sealed_byte(&b))
        .filter(|&v| v > 0);
    let sleep_units = if spec.brand == Brand::Pulsar {
        sleep_alt.or(sleep_primary)
    } else {
        sleep_primary.or(sleep_alt)
    };
    info.sleep_secs = sleep_units.map(|u| u16::from(u) * 10);

    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_and_request_frames_match_captures() {
        let status = build_simple(CMD_ONLINE);
        assert_eq!(status[0], 0x08);
        assert_eq!(status[1], 0x03);
        assert_eq!(status[16], 0x4A);

        let bat = build_simple(CMD_BATTERY);
        assert_eq!(bat[0], 0x08);
        assert_eq!(bat[1], 0x04);
        assert_eq!(bat[16], 0x49);
    }

    #[test]
    fn parses_real_captured_online_and_battery_replies() {
        // Real captures from ferloom-wdbm / vxe-r1-pro-max-battery / ATK 111A
        let linked = [
            0x08, 0x03, 0, 0, 0, 0x01, 0x01, 0xA5, 0x7C, 0x2D, 0, 0, 0, 0, 0, 0, 0xFA,
        ];
        assert_eq!(parse_online(&linked), Some(true));

        let unlinked = [
            0x08, 0x03, 0, 0, 0, 0x01, 0x00, 0xA5, 0x7C, 0x2D, 0, 0, 0, 0, 0, 0, 0xFB,
        ];
        assert_eq!(parse_online(&unlinked), Some(false));

        let cable = [
            0x08, 0x04, 0, 0, 0, 0x02, 0x5F, 0x01, 0x10, 0x7A, 0, 0, 0, 0, 0, 0, 0x5D,
        ];
        assert_eq!(parse_battery(&cable), Some((95, true, Some(4218))));

        let dongle = [
            0x08, 0x04, 0, 0, 0, 0x02, 0x64, 0x00, 0x10, 0x5D, 0, 0, 0, 0, 0, 0, 0x76,
        ];
        assert_eq!(parse_battery(&dongle), Some((100, false, Some(4189))));

        let mut corrupted = dongle;
        corrupted[16] ^= 1;
        assert_eq!(parse_battery(&corrupted), None);
    }

    #[test]
    fn decodes_pulsar_x1_and_3955_and_atk_dpi_records() {
        // Pulsar X2 CrazyLight / X2H CrazyLight captures from protocol-x2-crazylight.md
        assert_eq!(
            decode_dpi_stage(SensorKind::PulsarX1, &[0x27, 0x27, 0x00, 0x07]),
            Some(400)
        );
        assert_eq!(
            decode_dpi_stage(SensorKind::PulsarX1, &[0x4F, 0x4F, 0x00, 0xB7]),
            Some(800)
        );
        assert_eq!(
            decode_dpi_stage(SensorKind::PulsarX1, &[0x9F, 0x9F, 0x00, 0x17]),
            Some(1600)
        );
        assert_eq!(
            decode_dpi_stage(SensorKind::PulsarX1, &[0x3F, 0x3F, 0x44, 0x93]),
            Some(3200)
        );
        assert_eq!(
            decode_dpi_stage(SensorKind::PulsarX1, &[0x7F, 0x7F, 0x88, 0xCF]),
            Some(6400)
        );
        assert_eq!(
            decode_dpi_stage(SensorKind::PulsarX1, &[0x37, 0x37, 0x22, 0xC5]),
            Some(12800)
        );

        // XS-2 / 3955 6-byte records from protocol-feinmann-noctua.md & scyrox-v8s-testing.md
        assert_eq!(
            decode_dpi_stage(
                SensorKind::Pulsar3955,
                &[0x8F, 0x01, 0x8F, 0x01, 0x00, 0x35]
            ),
            Some(400)
        );
        assert_eq!(
            decode_dpi_stage(
                SensorKind::Pulsar3955,
                &[0x3F, 0x06, 0x3F, 0x06, 0x00, 0xCB]
            ),
            Some(1600)
        );
        assert_eq!(
            decode_dpi_stage(
                SensorKind::Scyrox3955,
                &[0xA7, 0x61, 0xA7, 0x61, 0x11, 0x34]
            ),
            Some(50000)
        );

        // ATK PAW3950Ultra 4-byte encoding (same multi-range formula)
        assert_eq!(
            decode_dpi_stage(SensorKind::AtkUltra, &[0x4F, 0x4F, 0x00, 0xB7]),
            Some(800)
        );
    }

    #[test]
    fn decodes_polling_rates_and_lod() {
        assert_eq!(decode_polling_rate(0x01), Some(1000));
        assert_eq!(decode_polling_rate(0x10), Some(2000));
        assert_eq!(decode_polling_rate(0x20), Some(4000));
        assert_eq!(decode_polling_rate(0x40), Some(8000));
        assert_eq!(decode_lod_mm(SensorKind::PulsarX1, 0x03), Some(0.7));
        assert_eq!(decode_lod_mm(SensorKind::Pulsar3955, 0x04), Some(1.0));
        assert_eq!(decode_lod_mm(SensorKind::Scyrox3955, 0x02), Some(0.9));
    }

    #[test]
    fn bibimbap_voltage_curve_and_online_addr_match_official_js() {
        // Real TenZ 2.0 voltages reported by user:
        assert_eq!(bibimbap_voltage_to_percent(4194, true), 99);
        assert_eq!(bibimbap_voltage_to_percent(4122, false), 100);
        // Exact 4110 mV boundary (fixes upstream JS `> 4110` / `< 4110` gap returning 0%)
        assert_eq!(bibimbap_voltage_to_percent(4110, false), 100);
        assert_eq!(bibimbap_voltage_to_percent(4110, true), 99);
        // Mid-range interpolation points from `b = [3050..4110]`
        assert_eq!(bibimbap_voltage_to_percent(4000, false), 75);
        assert_eq!(bibimbap_voltage_to_percent(3984, false), 71);
        assert_eq!(bibimbap_voltage_to_percent(3946, false), 62);
        // Official `0 -> 1` and `15 -> 16` bumps
        assert_eq!(bibimbap_voltage_to_percent(3540, false), 16);
        assert_eq!(bibimbap_voltage_to_percent(3050, false), 1);
        assert_eq!(bibimbap_voltage_to_percent(2900, false), 1);

        // Online reply address order: `Ut.addr = [frame[9], frame[8], frame[7]]`
        let linked = [
            0x08, 0x03, 0, 0, 0, 0x01, 0x01, 0xA5, 0x7C, 0x2D, 0, 0, 0, 0, 0, 0, 0xFA,
        ];
        assert_eq!(
            parse_online_with_addr(&linked),
            Some((true, [0x2D, 0x7C, 0xA5]))
        );
    }
}
