//! Ninjutso native HID protocol (strictly PID-whitelisted + Collection-verified, Read-Only).
//!
//! Covers:
//! 1. **Sora V2 1K / Wired (`VID 0x1915`, PID `AE1C` / `AE11..=AE16`)**:
//!    `UsagePage 0xFFA0:0x0001`, `feature_len >= 32`, Feature Report `0x05`, `cmd 0x15`:
//!    - `r[9]` = percent (`0` means `100%` on Sora V2!), `r[10]` = charging, `r[11]` = full,
//!      `r[12]` = online (`0` on USB cable -> treated as connected).
//! 2. **Sora V2 8K (`VID 0x1915`, PID `AE8A` / `AE8C`)**:
//!    `UsagePage 0xFFA0:0x0001`, `feature_len >= 74`: Feature `0x05` active profile ->
//!    Feature `0x04` 74B profile block with 16-bit LE checksum `sum(r[..71]) == r[72..74]`.
//! 3. **Sora V3 (`VID 0x093A`, `EB02` / `E010`) & TEN / TEN Air (`VID 0x093A`, `EB01` / `E020` / `EA01`)**:
//!    `UsagePage 0xFF01:0x0001`, `feature_len >= 16`, Feature Report `0x06`:
//!    `cmd 0x13` online (TEN), `cmd 0x12` battery %, `cmd 0x11` charging.
//!
//! Never matches generic `0x1915` / `0x093A` OEM mice outside the explicit PID whitelist + Collection
//! signature. All Feature transfers pad to `coll.feature_len` to prevent `ERROR_INVALID_USER_BUFFER`
//! on Windows collections with mixed Feature Report sizes. All models stay `ReadOnlySubmodel`.

use std::thread;
use std::time::Duration;

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PolledSlot, ProtocolError, RawFrame, ReadOnlyNotice, WriteCaps,
};
use crate::registry::{ConnectionMode, DeviceSpec, VID_NINJUTSO_093A, VID_NINJUTSO_1915};

const REPORT_LEGACY_05: u8 = 0x05;
const REPORT_LEGACY_8K_04: u8 = 0x04;
const REPORT_CURRENT_06: u8 = 0x06;

const LEGACY_CMD_STATUS: u8 = 0x15;
const LEGACY_CMD_PROFILE: u8 = 0x0D;
const LEGACY_CMD_PROFILE_DATA: u8 = 0x26;

const CURRENT_CMD_CHARGING: u8 = 0x11;
const CURRENT_CMD_BATTERY: u8 = 0x12;
const CURRENT_CMD_ONLINE: u8 = 0x13;

/// Strict Ninjutso PID whitelist — prevents ever misclaiming generic Nordic (`1915`) or PixArt (`093A`) OEM mice.
pub const fn is_whitelisted_pid(vid: u16, pid: u16) -> bool {
    match vid {
        VID_NINJUTSO_1915 => matches!(pid, 0xAE11..=0xAE16 | 0xAE1C | 0xAE8A | 0xAE8C),
        VID_NINJUTSO_093A => matches!(pid, 0xE010 | 0xEB02 | 0xE020 | 0xEA01 | 0xEB01),
        _ => false,
    }
}

const fn is_sora_v2_8k_pid(vid: u16, pid: u16) -> bool {
    vid == VID_NINJUTSO_1915 && matches!(pid, 0xAE8A | 0xAE8C)
}

pub fn canonical_key_for_device(vid: u16, pid: u16) -> String {
    match (vid, pid) {
        (VID_NINJUTSO_1915, 0xAE11..=0xAE16 | 0xAE1C) => format!("{vid:04x}_ae1c"),
        (VID_NINJUTSO_1915, 0xAE8A | 0xAE8C) => format!("{vid:04x}_ae8a"),
        (VID_NINJUTSO_093A, 0xE010 | 0xEB02) => format!("{vid:04x}_eb02"),
        (VID_NINJUTSO_093A, 0xE020 | 0xEA01 | 0xEB01) => format!("{vid:04x}_eb01"),
        _ => format!("{vid:04x}_{pid:04x}"),
    }
}

/// Strict Collection + PID whitelist matcher (`feature_len >= min_len` avoids Windows mixed-report rejections).
pub fn collection_matches(coll: &HidCollection, spec: &DeviceSpec) -> bool {
    if !is_whitelisted_pid(coll.vid, coll.pid) || !is_whitelisted_pid(spec.vid, spec.pid) {
        return false;
    }
    match coll.vid {
        VID_NINJUTSO_1915 if is_sora_v2_8k_pid(coll.vid, coll.pid) => {
            coll.usage_page == 0xFFA0 && coll.usage == 0x0001 && coll.feature_len >= 74
        }
        VID_NINJUTSO_1915 => {
            coll.usage_page == 0xFFA0 && coll.usage == 0x0001 && coll.feature_len >= 32
        }
        VID_NINJUTSO_093A => {
            coll.usage_page == 0xFF01 && coll.usage == 0x0001 && coll.feature_len >= 16
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Sora V2 1K / Wired (`0x1915`, Report `0x05`, 32B)
// ---------------------------------------------------------------------------

pub fn build_sora_v2_request() -> [u8; 32] {
    let mut r = [0u8; 32];
    r[0] = REPORT_LEGACY_05;
    r[1] = LEGACY_CMD_STATUS;
    r[4] = 0x01;
    r
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoraV2Reading {
    Level {
        percent: u8,
        charging: bool,
        full: bool,
    },
    Asleep,
}

/// Parses a Sora V2 Report `0x05` reply (`0` means `100%`; `online == 0` on wireless means asleep).
pub fn parse_sora_v2_reply(raw: &[u8], wired: bool) -> Option<SoraV2Reading> {
    if raw.len() < 13 || raw[0] != REPORT_LEGACY_05 || raw[1] != LEGACY_CMD_STATUS || raw[9] > 100 {
        return None;
    }
    if !wired && raw[12] == 0 {
        return Some(SoraV2Reading::Asleep);
    }
    let pct = if raw[9] == 0 { 100 } else { raw[9] };
    Some(SoraV2Reading::Level {
        percent: pct,
        charging: raw[10] != 0,
        full: raw[11] != 0,
    })
}

fn read_sora_v2(coll: &HidCollection, wired: bool) -> Result<BatteryInfo, ProtocolError> {
    let handle = HidHandle::open_feature(coll)?;
    let req = build_sora_v2_request();
    for attempt in 0..4 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(75));
        }
        handle.set_feature(&req)?;
        thread::sleep(Duration::from_millis(15));
        if let Ok(raw) = handle.get_feature(REPORT_LEGACY_05)
            && let Some(parsed) = parse_sora_v2_reply(&raw, wired)
        {
            return match parsed {
                SoraV2Reading::Level {
                    percent,
                    charging,
                    full,
                } => Ok(BatteryInfo {
                    online: true,
                    percent: Some(percent),
                    voltage_percent: None,
                    charging: Some(charging || (wired && !full)),
                    voltage_mv: None,
                    device_addr: None,
                    detected_model: None,
                    raw_battery: Some(RawFrame::from_slice(&raw)),
                    raw_online: None,
                }),
                SoraV2Reading::Asleep => Ok(BatteryInfo::offline(
                    None,
                    None,
                    Some(RawFrame::from_slice(&raw)),
                )),
            };
        }
    }
    Ok(BatteryInfo::offline(None, None, None))
}

// ---------------------------------------------------------------------------
// Sora V2 8K (`0x1915:AE8A / AE8C`, Report `0x04`, 74B)
// ---------------------------------------------------------------------------

/// Parses a 74-byte Sora V2 8K Report `0x04` reply whose 16-bit LE checksum (`sum(r[..71])`) holds.
pub fn parse_sora_8k_reply(raw: &[u8]) -> Option<(u8, bool)> {
    if raw.len() < 74 || raw[0] != REPORT_LEGACY_8K_04 || raw[16] > 100 || raw[17] > 1 {
        return None;
    }
    let sum: u16 = raw[..71].iter().map(|&b| u16::from(b)).sum();
    let expected = u16::from_le_bytes([raw[72], raw[73]]);
    if sum != expected {
        return None;
    }
    let pct = raw[16];
    let chg = raw[17] == 1;
    if pct == 0 && !chg {
        return None;
    }
    Some((pct, chg))
}

fn read_sora_8k(coll: &HidCollection) -> Result<BatteryInfo, ProtocolError> {
    let handle = HidHandle::open_feature(coll)?;
    let mut prof_req = [0u8; 32];
    prof_req[..8].copy_from_slice(&[REPORT_LEGACY_05, LEGACY_CMD_PROFILE, 0, 0, 1, 0, 0, 0x16]);
    handle.set_feature(&prof_req)?;
    thread::sleep(Duration::from_millis(15));
    let prof_raw = handle.get_feature(REPORT_LEGACY_05)?;
    let profile = prof_raw.get(9).copied().unwrap_or(0);
    if profile == 0 {
        return Ok(BatteryInfo::offline(None, None, None));
    }

    let mut data_req = [0u8; 74];
    data_req[..7].copy_from_slice(&[
        REPORT_LEGACY_8K_04,
        LEGACY_CMD_PROFILE_DATA,
        0,
        0,
        1,
        0,
        profile,
    ]);
    handle.set_feature(&data_req)?;
    thread::sleep(Duration::from_millis(90));
    let raw = handle.get_feature(REPORT_LEGACY_8K_04)?;
    if let Some((pct, chg)) = parse_sora_8k_reply(&raw) {
        return Ok(BatteryInfo {
            online: true,
            percent: Some(pct),
            voltage_percent: None,
            charging: Some(chg),
            voltage_mv: None,
            device_addr: None,
            detected_model: None,
            raw_battery: Some(RawFrame::from_slice(&raw)),
            raw_online: None,
        });
    }
    Ok(BatteryInfo::offline(
        None,
        None,
        Some(RawFrame::from_slice(&raw)),
    ))
}

// ---------------------------------------------------------------------------
// Sora V3 & TEN / TEN Air (`0x093A`, Report `0x06`, 16B)
// ---------------------------------------------------------------------------

pub fn build_feature06_request(cmd: u8) -> [u8; 16] {
    let mut r = [0u8; 16];
    r[0] = REPORT_CURRENT_06;
    r[1] = cmd;
    r[4] = 0x01;
    r
}

pub fn parse_feature06_reply(raw: &[u8], cmd: u8) -> Option<u8> {
    (raw.len() >= 16 && raw[0] == REPORT_CURRENT_06 && raw[1] == cmd).then(|| raw[8])
}

fn feature06_ask(handle: &HidHandle, cmd: u8) -> Option<(u8, RawFrame)> {
    handle.set_feature(&build_feature06_request(cmd)).ok()?;
    for _ in 0..3 {
        thread::sleep(Duration::from_millis(30));
        if let Ok(raw) = handle.get_feature(REPORT_CURRENT_06)
            && let Some(val) = parse_feature06_reply(&raw, cmd)
        {
            return Some((val, RawFrame::from_slice(&raw)));
        }
    }
    None
}

fn read_feature06(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    let handle = HidHandle::open_feature(coll)?;
    let asks_online = matches!(spec.pid, 0xE020 | 0xEA01 | 0xEB01);
    let mut raw_online = None;
    if asks_online {
        let Some((online_byte, raw)) = feature06_ask(&handle, CURRENT_CMD_ONLINE) else {
            return Ok(BatteryInfo::offline(None, None, None));
        };
        raw_online = Some(raw);
        if online_byte != 1 {
            return Ok(BatteryInfo::offline(None, raw_online, None));
        }
    }
    let Some((pct, raw_bat)) = feature06_ask(&handle, CURRENT_CMD_BATTERY) else {
        return Ok(BatteryInfo::offline(None, raw_online, None));
    };
    if pct > 100 || (!asks_online && pct == 0) {
        return Ok(BatteryInfo::offline(None, raw_online, Some(raw_bat)));
    }
    let charging = feature06_ask(&handle, CURRENT_CMD_CHARGING).map(|(v, _)| v != 0);
    Ok(BatteryInfo {
        online: true,
        percent: Some(pct),
        voltage_percent: None,
        charging,
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: Some(raw_bat),
        raw_online,
    })
}

pub fn poll_endpoint_devices(
    coll: &HidCollection,
    spec: &DeviceSpec,
    fetch_driver: bool,
) -> Vec<PolledSlot> {
    let battery = read_battery(coll, spec);
    let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
        let info = DriverInfo::default();
        let caps = write_capabilities(spec, &info);
        Some((info, caps))
    } else {
        None
    };
    vec![PolledSlot {
        device_index: 0xFF,
        canonical_key: Some(canonical_key_for_device(spec.vid, spec.pid)),
        dynamic_name: None,
        battery,
        driver,
    }]
}

pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    if !is_whitelisted_pid(spec.vid, spec.pid) {
        return Err(ProtocolError::Unsupported(
            "non-Ninjutso OEM device rejected",
        ));
    }
    match spec.vid {
        VID_NINJUTSO_1915 if is_sora_v2_8k_pid(spec.vid, spec.pid) => read_sora_8k(coll),
        VID_NINJUTSO_1915 => read_sora_v2(coll, spec.connection == ConnectionMode::Wired),
        VID_NINJUTSO_093A => read_feature06(coll, spec),
        _ => Err(ProtocolError::Unsupported("unsupported Ninjutso VID")),
    }
}

/// All NinjaForce models stay strictly read-only (`ReadOnlySubmodel`) pending hardware write verification.
pub fn write_capabilities(_spec: &DeviceSpec, _info: &DriverInfo) -> WriteCaps {
    WriteCaps {
        readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
        ..WriteCaps::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ProtocolKind, SensorKind};

    fn fake_coll(vid: u16, pid: u16, page: u16, usage: u16, feat_len: u16) -> HidCollection {
        HidCollection {
            path: String::new(),
            vid,
            pid,
            version_number: 0,
            interface: None,
            usage_page: page,
            usage,
            input_len: 0,
            output_len: 0,
            feature_len: feat_len,
            product: String::new(),
            manufacturer: String::new(),
        }
    }

    #[test]
    fn rejects_non_ninjutso_shared_vid_oems_and_decodes_all_generations() {
        // Generic PixArt (0x093A:0x2510) and generic Nordic (0x1915:0x1234) MUST be rejected!
        let oem_pixart = fake_coll(VID_NINJUTSO_093A, 0x2510, 0xFF01, 0x0001, 16);
        let oem_nordic = fake_coll(VID_NINJUTSO_1915, 0x1234, 0xFFA0, 0x0001, 32);
        let spec_fake_pixart = DeviceSpec {
            vid: VID_NINJUTSO_093A,
            pid: 0x2510,
            default_name: "OEM Mouse",
            brand: Brand::Ninjutso,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Ninjutso,
            default_sensor: SensorKind::Native,
        };
        assert!(!collection_matches(&oem_pixart, &spec_fake_pixart));
        assert!(!is_whitelisted_pid(VID_NINJUTSO_1915, 0x1234));
        assert!(!collection_matches(
            &oem_nordic,
            &DeviceSpec {
                vid: VID_NINJUTSO_1915,
                pid: 0x1234,
                ..spec_fake_pixart
            }
        ));

        // Mixed FeatureReportByteLength >= 32 (e.g. 74B collection sharing 0x04 and 0x05) matches cleanly
        let sora_v2_spec = DeviceSpec {
            vid: VID_NINJUTSO_1915,
            pid: 0xAE1C,
            default_name: "Ninjutso Sora V2",
            ..spec_fake_pixart
        };
        let sora_v2_coll = fake_coll(VID_NINJUTSO_1915, 0xAE1C, 0xFFA0, 0x0001, 74);
        assert!(collection_matches(&sora_v2_coll, &sora_v2_spec));

        // Sora V2 0 => 100%, wireless online=0 => asleep, wired online=0 => connected
        let mut r = [0u8; 32];
        r[0] = REPORT_LEGACY_05;
        r[1] = LEGACY_CMD_STATUS;
        r[9] = 0; // 100%
        r[10] = 0;
        r[11] = 1;
        r[12] = 0;
        assert_eq!(parse_sora_v2_reply(&r, false), Some(SoraV2Reading::Asleep));
        assert_eq!(
            parse_sora_v2_reply(&r, true),
            Some(SoraV2Reading::Level {
                percent: 100,
                charging: false,
                full: true
            })
        );

        // Sora V2 8K checksum verification
        let mut r8k = [0u8; 74];
        r8k[0] = REPORT_LEGACY_8K_04;
        r8k[16] = 87;
        r8k[17] = 1;
        assert_eq!(parse_sora_8k_reply(&r8k), None); // bad checksum
        let sum = (4u16 + 87 + 1).to_le_bytes();
        r8k[72..74].copy_from_slice(&sum);
        assert_eq!(parse_sora_8k_reply(&r8k), Some((87, true)));

        // Feature 06 (TEN / Sora V3)
        let mut r06 = [0u8; 16];
        r06[0] = REPORT_CURRENT_06;
        r06[1] = CURRENT_CMD_BATTERY;
        r06[8] = 64;
        assert_eq!(parse_feature06_reply(&r06, CURRENT_CMD_BATTERY), Some(64));
    }
}
