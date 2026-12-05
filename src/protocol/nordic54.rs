//! Nordic nRF54L15 64-byte Report 0x08 protocol (`FF05:0001`, command `0x72`).
//!
//! Verified against `Fan4Metal/mouse_tray` (`nordic54.py`) and `ferloom-wdbm` (`atk_zero.rs`):
//! - Request: `[0x08, 0x7D, 0x72, 0x02, 0x00, link_idx, sub_cmd, 0x01, 0...]`
//!     - `link_idx`: `0x00` on USB cable, `0x01` behind 2.4G receiver.
//!     - `sub_cmd`: `0x07` = battery %, `0x08` = wired charge state (`0x02` = charging).
//! - Reply:   `[0x08, 0x72, status, len, 0x00, sub_cmd, 0x01, value, mv_lo, mv_hi, ...]`
//!     - `status == 0x00` means fresh reply from mouse; non-zero means asleep/unlinked.

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{BatteryInfo, DriverInfo, ProtocolError, RawFrame};
use crate::registry::{ConnectionMode, DeviceSpec};

const REPORT_ID: u8 = 0x08;
const FRAME_LEN: usize = 64;
const CMD_QUERY: u8 = 0x72;
const SUB_BATTERY: u8 = 0x07;
const SUB_CABLE_STATE: u8 = 0x08;

/// Builds a 64-byte Nordic nRF54L15 (`0x72`) query frame.
pub fn build_request(sub_cmd: u8, wired: bool) -> [u8; FRAME_LEN] {
    let mut buf = [0u8; FRAME_LEN];
    buf[0] = REPORT_ID;
    buf[1] = 0x7D;
    buf[2] = CMD_QUERY;
    buf[3] = 0x02;
    buf[5] = u8::from(!wired);
    buf[6] = sub_cmd;
    buf[7] = 0x01;
    buf
}

/// Parses a `0x72` reply for `sub_cmd`.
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
        match dev.transact(&chg_req, 400, |f| parse_reply(f, SUB_CABLE_STATE, true)) {
            Ok(Ok((state, _))) => Some(state == 0x02),
            _ => Some(percent < 100),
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

/// Full driver info stub for Nordic nRF54L15 devices (unsupported fields return `None`).
pub fn read_driver_info(
    _coll: &HidCollection,
    _spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    Ok(DriverInfo::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_parses_nordic54_battery() {
        let req = build_request(SUB_BATTERY, false);
        assert_eq!(&req[..8], &[0x08, 0x7D, 0x72, 0x02, 0x00, 0x01, 0x07, 0x01]);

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
}
