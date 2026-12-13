//! BenQ ZOWIE (`VID 0x04A5`) strictly read-only driverless battery/voltage protocol.
//!
//! Covers:
//! - DW 4K / U2 receivers (`0x800A`, `0x8008`): opens sibling `0xFF04` (16B input) FIRST, then
//!   sends ONLY `[0x08, 0xB4, 0x15, 0..]` on `0xFF03` (16B output). Reply `[0x09, HH, LL, 0x00, 0xC8]`
//!   decodes `mv = (HH*256 + LL) * 10` (`0` = asleep/offline; `0xE6` = invalid).
//! - EC-CW (`0x8005` wired, `0x8006` wireless): sends ONLY `[0x00, 0xA5, 0x03, 0..]` (65B) on
//!   the vendor collection (other commands can reboot the receiver). Reply carries LE `mv` at
//!   `[0..2]` (`0` = asleep/offline) and optional percentage at `[2]`.
//!
//! Hardware has no software driver; `write_capabilities()` strictly returns `DriverlessHardware`.

use std::time::{Duration, Instant};

use crate::battery_state::interpolate_voltage_percent;
use crate::hid::{HidCollection, HidError, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, ProtocolError, RawFrame, ReadOnlyNotice, WriteCaps,
};
use crate::registry::{ConnectionMode, DeviceSpec};

/// ZOWIE Li-ion discharge curve (millivolts -> percent).
const ZOWIE_MV_TABLE: [u16; 6] = [4200, 4000, 3890, 3760, 3680, 3500];
const ZOWIE_PCT_TABLE: [u8; 6] = [100, 75, 50, 25, 10, 0];

/// Converts a ZOWIE battery voltage in millivolts to percentage (`0..=100`).
pub fn voltage_to_percent(mv: u16) -> u8 {
    interpolate_voltage_percent(mv, &ZOWIE_MV_TABLE, &ZOWIE_PCT_TABLE)
}

/// Returns `true` when the PID uses the DW / U2 dual-collection (`0xFF03`/`0xFF04`) protocol.
pub const fn is_dw_u2_pid(pid: u16) -> bool {
    matches!(pid, 0x8008 | 0x800A)
}

/// Builds the exact 16-byte DW / U2 battery query frame (ONLY command ever sent to DW/U2).
pub const fn build_dw_query() -> [u8; 16] {
    let mut buf = [0u8; 16];
    buf[0] = 0x08;
    buf[1] = 0xB4;
    buf[2] = 0x15;
    buf
}

/// Builds the exact 65-byte EC-CW battery query frame (ONLY command ever sent to EC-CW).
pub const fn build_cw_query() -> [u8; 65] {
    let mut buf = [0u8; 65];
    buf[0] = 0x00;
    buf[1] = 0xA5;
    buf[2] = 0x03;
    buf
}

/// Parses a DW / U2 `0xFF04` 16-byte input reply.
/// Returns `Ok(Some(mv))` when online with valid millivolts, `Ok(None)` when asleep (`mv == 0`),
/// or `Err` when the frame does not match the battery reply header (`[0x09, _, _, 0x00, 0xC8]`).
pub fn parse_dw_reply(frame: &[u8]) -> Result<Option<u16>, ProtocolError> {
    if frame.len() < 5 || frame[0] != 0x09 || frame[3] != 0x00 || frame[4] != 0xC8 {
        return Err(ProtocolError::InvalidReply("unexpected ZOWIE DW header"));
    }
    if frame[1] == 0xE6 {
        return Err(ProtocolError::InvalidReply("ZOWIE DW sentinel 0xE6"));
    }
    let raw = u16::from_be_bytes([frame[1], frame[2]]);
    let mv = raw.saturating_mul(10);
    if mv == 0 {
        return Ok(None);
    }
    if !(2800..=4600).contains(&mv) {
        return Err(ProtocolError::InvalidReply("ZOWIE DW voltage out of range"));
    }
    Ok(Some(mv))
}

/// Parses an EC-CW 64/65-byte reply into `Some((mv, optional_raw_pct))` or `None` when sleeping.
pub fn parse_cw_reply(frame: &[u8]) -> Result<Option<(u16, Option<u8>)>, ProtocolError> {
    let p = if frame.len() >= 65 && frame[0] == 0x00 {
        &frame[1..]
    } else {
        frame
    };
    if p.len() < 3 {
        return Err(ProtocolError::InvalidReply("ZOWIE CW reply too short"));
    }
    let mv = u16::from_le_bytes([p[0], p[1]]);
    if mv == 0 {
        return Ok(None);
    }
    if !(3000..=4500).contains(&mv) {
        return Err(ProtocolError::InvalidReply("ZOWIE CW voltage out of range"));
    }
    let pct = (1..=100).contains(&p[2]).then_some(p[2]);
    Ok(Some((mv, pct)))
}

/// Finds the sibling `0xFF04` (16B input) collection belonging to the same physical ZOWIE DW/U2 device.
pub fn find_dw_input_sibling<'a>(
    out_coll: &HidCollection,
    all_colls: &'a [HidCollection],
) -> Option<&'a HidCollection> {
    let key = out_coll.physical_sibling_key();
    all_colls
        .iter()
        .find(|c| {
            c.vid == out_coll.vid
                && c.pid == out_coll.pid
                && c.usage_page == 0xFF04
                && c.input_len == 16
                && c.physical_sibling_key() == key
        })
        .or_else(|| {
            all_colls.iter().find(|c| {
                c.vid == out_coll.vid
                    && c.pid == out_coll.pid
                    && c.usage_page == 0xFF04
                    && c.input_len == 16
            })
        })
}

/// Lightweight read-only battery/voltage query for ZOWIE DW/U2 and EC-CW devices.
pub fn read_battery(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
) -> Result<BatteryInfo, ProtocolError> {
    if is_dw_u2_pid(spec.pid) {
        let Some(in_coll) = find_dw_input_sibling(coll, all_colls) else {
            return Err(ProtocolError::InvalidReply(
                "missing sibling 0xFF04 input collection for ZOWIE DW/U2",
            ));
        };
        // Open input handle FIRST so the reply is never missed after writing on 0xFF03.
        let in_dev = HidHandle::open_read_only(in_coll).or_else(|_| HidHandle::open_rw(in_coll))?;
        in_dev.flush();
        let out_dev = HidHandle::open_write_only(coll).or_else(|_| HidHandle::open_rw(coll))?;

        let req = build_dw_query();
        out_dev.write_report(&req, 500)?;

        let deadline = Instant::now() + Duration::from_millis(450);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(BatteryInfo::offline(None, None, None));
            }
            let rem_ms = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(u32::MAX as u128) as u32;
            match in_dev.read_report(rem_ms.max(1)) {
                Ok(frame) => {
                    if let Ok(parsed) = parse_dw_reply(&frame) {
                        let raw = Some(RawFrame::from_slice(&frame));
                        return match parsed {
                            None => Ok(BatteryInfo::offline(None, None, raw)),
                            Some(mv) => {
                                let pct = voltage_to_percent(mv);
                                Ok(BatteryInfo {
                                    online: true,
                                    percent: Some(pct),
                                    voltage_percent: Some(pct),
                                    charging: Some(false),
                                    voltage_mv: Some(mv),
                                    device_addr: None,
                                    detected_model: None,
                                    raw_battery: raw,
                                    raw_online: None,
                                })
                            }
                        };
                    }
                }
                Err(HidError::Timeout) => return Ok(BatteryInfo::offline(None, None, None)),
                Err(e) => return Err(ProtocolError::Hid(e)),
            }
        }
    }

    // EC-CW (`0x8005` wired / `0x8006` wireless)
    let dev = HidHandle::open_rw(coll)?;
    let req = build_cw_query();
    let frame = match dev.transact(&req, 500, |f| Some(f.to_vec())) {
        Ok(f) => f,
        Err(HidError::Timeout) => return Ok(BatteryInfo::offline(None, None, None)),
        Err(e) => return Err(ProtocolError::Hid(e)),
    };
    let raw = Some(RawFrame::from_slice(&frame));
    match parse_cw_reply(&frame)? {
        None => Ok(BatteryInfo::offline(None, None, raw)),
        Some((mv, raw_pct)) => {
            let v_pct = voltage_to_percent(mv);
            Ok(BatteryInfo {
                online: true,
                percent: raw_pct.or(Some(v_pct)),
                voltage_percent: Some(v_pct),
                charging: Some(spec.connection == ConnectionMode::Wired),
                voltage_mv: Some(mv),
                device_addr: None,
                detected_model: None,
                raw_battery: raw,
                raw_online: None,
            })
        }
    }
}

/// BenQ ZOWIE mice are driverless hardware: strictly read-only with explicit `DriverlessHardware` notice.
pub fn write_capabilities(_spec: &DeviceSpec, _info: &DriverInfo) -> WriteCaps {
    WriteCaps {
        writable: false,
        readonly_notice: Some(ReadOnlyNotice::DriverlessHardware),
        ..WriteCaps::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ProtocolKind, SensorKind, VID_ZOWIE};

    #[test]
    fn zowie_voltage_curve_and_dw_cw_frame_parsers_are_exact() {
        assert_eq!(voltage_to_percent(4200), 100);
        assert_eq!(voltage_to_percent(4000), 75);
        assert_eq!(voltage_to_percent(3890), 50);
        assert_eq!(voltage_to_percent(3760), 25);
        assert_eq!(voltage_to_percent(3680), 10);
        assert_eq!(voltage_to_percent(3500), 0);
        // Midpoint between 4000 (75%) and 4200 (100%) -> 88% (4100 mV)
        assert_eq!(voltage_to_percent(4100), 88);

        // DW reply: 0x0190 = 400 -> 4000 mV -> 75%
        let dw_ok = [0x09, 0x01, 0x90, 0x00, 0xC8, 0, 0, 0];
        assert_eq!(parse_dw_reply(&dw_ok).unwrap(), Some(4000));

        // DW sleeping: 0 mV -> None
        let dw_sleep = [0x09, 0x00, 0x00, 0x00, 0xC8, 0, 0, 0];
        assert_eq!(parse_dw_reply(&dw_sleep).unwrap(), None);

        // DW invalid sentinel 0xE6 -> Err
        let dw_bad = [0x09, 0xE6, 0x00, 0x00, 0xC8, 0, 0, 0];
        assert!(parse_dw_reply(&dw_bad).is_err());

        // EC-CW reply with leading Report ID 0: 3890 mV = 0x0F32 LE (`[0x32, 0x0F]`), pct = 52
        let mut cw_ok = [0u8; 65];
        cw_ok[1] = 0x32;
        cw_ok[2] = 0x0F;
        cw_ok[3] = 52;
        assert_eq!(parse_cw_reply(&cw_ok).unwrap(), Some((3890, Some(52))));

        // EC-CW sleeping: 0 mV -> None
        let cw_sleep = [0u8; 65];
        assert_eq!(parse_cw_reply(&cw_sleep).unwrap(), None);

        // Capabilities are strictly read-only DriverlessHardware
        let spec = DeviceSpec {
            vid: VID_ZOWIE,
            pid: 0x800A,
            default_name: "ZOWIE DW 4K Receiver",
            brand: Brand::Zowie,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Zowie,
            default_sensor: SensorKind::Native,
        };
        let caps = write_capabilities(&spec, &DriverInfo::default());
        assert!(!caps.writable);
        assert_eq!(
            caps.readonly_notice,
            Some(ReadOnlyNotice::DriverlessHardware)
        );
    }
}
