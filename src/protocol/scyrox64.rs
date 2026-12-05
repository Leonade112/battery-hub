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
//!   split-axis overrides (`0x25` flags + `0x23` values), and polling rate (`rx[18..20]`).

use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{BatteryInfo, DriverInfo, ProtocolError, RawFrame};
use crate::registry::{DeviceSpec, lookup_scyrox_v2_paired};

const REPORT_ID: u8 = 0x08;
const FRAME_LEN: usize = 64;

const CMD_READ_PROFILES: u8 = 0x01;
const CMD_VERSION_PRIMARY: u8 = 0x18;
const CMD_VERSION_ALT: u8 = 0x21;
const CMD_AXIS_VALUES: u8 = 0x23;
const CMD_AXIS_FLAGS: u8 = 0x25;
const CMD_DEVICE_STATUS: u8 = 0x2E;

/// Builds a 64-byte S-Center 2.0 output report with additive checksum at byte 63.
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

/// Decodes a validated S-Center 2.0 `0x01` active profile frame (plus optional split-axis frames).
pub fn parse_profile_info(
    config: &[u8],
    axis_flags: Option<&[u8]>,
    axis_values: Option<&[u8]>,
) -> Option<(u8, u8, Vec<u32>, Option<u16>)> {
    if config.len() < FRAME_LEN || config[3] < 2 {
        return None;
    }
    let active_profile = config[4] + 1;
    let active_idx = config[6];
    let count = config[7];
    if !(1..=5).contains(&count) || active_idx >= count {
        return None;
    }

    let mut stages = Vec::with_capacity(usize::from(count));
    for i in 0..usize::from(count) {
        let mut dpi = u16::from_le_bytes([config[8 + i * 2], config[9 + i * 2]]);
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

    let raw_hz = u16::from_le_bytes([config[18], config[19]]);
    let polling_hz = match raw_hz {
        125 | 250 | 500 | 1000 | 2000 | 4000 | 8000 => Some(raw_hz),
        _ => None,
    };

    Some((active_profile, active_idx + 1, stages, polling_hz))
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

/// Full driver-parameter query for Scyrox `395A`: paired model identity, firmware versions,
/// active profile, DPI stages, and polling rate. Unsupported fields remain `None`.
pub fn read_driver_info(
    coll: &HidCollection,
    _spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;
    let mut info = DriverInfo::default();

    // 1. Check connection and paired mouse PID via `0x2E`.
    if let Ok((status, _)) = query_status(&dev) {
        info.detected_model = lookup_scyrox_v2_paired(status.paired_vid, status.paired_pid);
        if !status.connected {
            return Ok(info);
        }
    }

    // 2. Query firmware versions (`0x18` and `0x21`).
    info.mouse_firmware = query_version(&dev, CMD_VERSION_PRIMARY);
    info.dongle_firmware = query_version(&dev, CMD_VERSION_ALT);

    // 3. Stream profile configuration via `0x01` until end-of-stream (`rx[1]==0x01 && rx[3]==0`).
    let req = build_packet(&[CMD_READ_PROFILES]);
    dev.flush();
    if dev.write_report(&req, 500).is_ok() {
        let deadline = Instant::now() + Duration::from_millis(1400);
        let mut active_config: Option<Vec<u8>> = None;
        let mut active_flags: Option<Vec<u8>> = None;
        let mut active_axes: Option<Vec<u8>> = None;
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
                    }
                }
                CMD_AXIS_FLAGS if reading_active_profile => {
                    active_flags = Some(frame);
                }
                CMD_AXIS_VALUES if reading_active_profile => {
                    active_axes = Some(frame);
                }
                _ => {}
            }
        }
        dev.flush();

        if let Some(cfg) = active_config.as_deref()
            && let Some((profile, active_stage, stages, polling_hz)) =
                parse_profile_info(cfg, active_flags.as_deref(), active_axes.as_deref())
        {
            info.active_profile = Some(profile);
            info.active_dpi_stage = Some(active_stage);
            info.active_dpi = stages.get(usize::from(active_stage - 1)).copied();
            info.dpi_stages = Some(stages);
            info.polling_rate_hz = polling_hz;
        }
    }

    Ok(info)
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

        // Profile frame with 3 stages (400, 800, 1600) and 4000 Hz polling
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
        prof[18..20].copy_from_slice(&4000u16.to_le_bytes());
        prof[20] = 75;
        prof[63] = prof[..63].iter().fold(0u8, |a, &b| a.wrapping_add(b));

        assert_eq!(parse_profile_battery(&prof), Some(75));
        let (p, stage, stages, hz) = parse_profile_info(&prof, None, None).unwrap();
        assert_eq!(p, 2);
        assert_eq!(stage, 3);
        assert_eq!(stages, vec![400, 800, 1600]);
        assert_eq!(hz, Some(4000));
    }
}
