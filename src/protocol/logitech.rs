//! Logitech (`VID 0x046D`) HID++ 2.0 protocol.
//!
//! Clean-room HID++ 2.0 implementation over Win32 HID:
//! - Dual-channel Windows collection pairing: pairs sibling `0xFF00:0x0001` (7B `0x10`) and
//!   `0xFF00:0x0002` (20B `0x11`) collections (or BLE `0xFF43` 20B `0x11`) on the same physical USB
//!   device, always transmitting report lengths matching the opened handle.
//! - Rotating `SW_IDS = [0x0D, 0x0E, 0x0C, 0x09]` so delayed notifications/replies never corrupt
//!   subsequent feature index lookups.
//! - Multi-slot receiver enumeration (`1..=6`): discovers paired **Mice only** via `0xB5` pairing
//!   registers (skipping keyboards, empty slots, and unresponsive HID++ 1.0 legacy devices without
//!   blocking sibling slots).
//! - Unified wired+wireless cache key: prefers `0x0003` (`DeviceInformation` UnitID) or receiver
//!   pairing serial (`logi_<serial_hex>`), falling back to remembered slot UnitID or
//!   `046d_<pid>_s<slot>` only when unavailable.
//! - Battery fallback priority: `0x1004` Unified Battery -> `0x1001` Battery Voltage (+ Li-ion
//!   curve) -> `0x1000` Battery Level Status.
//! - **`0x8100` Onboard Profiles Safety Guard**: checks `getMode` (`func 2`); if `mode == 0x01`
//!   (Onboard Memory Mode), NEVER switches to Host mode — locks writes read-only with
//!   `ReadOnlyNotice::OnboardProfileMode` while still showing live DPI & polling rate!

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::battery_state::interpolate_voltage_percent;
use crate::hid::{HidCollection, HidError, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PlannedWrite, PolledSlot, ProtocolError, RawFrame, ReadOnlyNotice,
    WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::{ConnectionMode, DeviceSpec};

const RID_SHORT: u8 = 0x10;
const RID_LONG: u8 = 0x11;
const SHORT_LEN: usize = 7;
const LONG_LEN: usize = 20;

const FEAT_ROOT: u16 = 0x0000;
const FEAT_DEVICE_INFO: u16 = 0x0003;
const FEAT_DEVICE_NAME: u16 = 0x0005;
const FEAT_BATTERY_STATUS: u16 = 0x1000;
const FEAT_BATTERY_VOLTAGE: u16 = 0x1001;
const FEAT_UNIFIED_BATTERY: u16 = 0x1004;
const FEAT_ADJUSTABLE_DPI: u16 = 0x2201;
const FEAT_EXT_ADJUSTABLE_DPI: u16 = 0x2202;
const FEAT_REPORT_RATE: u16 = 0x8060;
const FEAT_EXT_REPORT_RATE: u16 = 0x8061;
const FEAT_ONBOARD_PROFILES: u16 = 0x8100;

const ONBOARD_MODE_ONBOARD: u8 = 0x01;

const SW_IDS: [u8; 4] = [0x0D, 0x0E, 0x0C, 0x09];
static SW_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Remembered `(physical_sibling_key, slot_idx) -> unit_hex` so a sleeping slot keeps its unified
/// `logi_<unit>` key even while `0x0003` is temporarily unreachable.
static REMEMBERED_UNITS: Mutex<Vec<(String, u8, String)>> = Mutex::new(Vec::new());

fn next_sw_id() -> u8 {
    SW_IDS[SW_SEQ.fetch_add(1, Ordering::Relaxed) % SW_IDS.len()]
}

fn remember_slot_unit(phys_key: &str, slot: u8, unit: &str) {
    if let Ok(mut list) = REMEMBERED_UNITS.lock() {
        if let Some((_, _, existing)) = list
            .iter_mut()
            .find(|(k, s, _)| k == phys_key && *s == slot)
        {
            existing.clear();
            existing.push_str(unit);
        } else {
            list.push((phys_key.to_string(), slot, unit.to_string()));
        }
    }
}

fn lookup_remembered_unit(phys_key: &str, slot: u8) -> Option<String> {
    REMEMBERED_UNITS
        .lock()
        .ok()?
        .iter()
        .find(|(k, s, _)| k == phys_key && *s == slot)
        .map(|(_, _, u)| u.clone())
}

/// Logitech Li-ion discharge curve (mV -> %).
const LOGI_MV_TABLE: [u16; 12] = [
    4186, 4067, 3989, 3922, 3859, 3811, 3778, 3751, 3717, 3671, 3600, 3500,
];
const LOGI_PCT_TABLE: [u8; 12] = [100, 90, 80, 70, 60, 50, 40, 30, 20, 10, 5, 0];

pub fn li_ion_voltage_percent(mv: u16) -> u8 {
    interpolate_voltage_percent(mv, &LOGI_MV_TABLE, &LOGI_PCT_TABLE)
}

pub const fn is_bolt_receiver(pid: u16) -> bool {
    pid == 0xC548
}

pub const fn is_known_receiver(pid: u16) -> bool {
    matches!(
        pid,
        0xC52B | 0xC539 | 0xC53A | 0xC53F | 0xC541 | 0xC545 | 0xC547 | 0xC548 | 0xC54D | 0xC551
    )
}

/// Builds a 20-byte HID++ 2.0 long report (`0x11`) or 7-byte short report (`0x10`).
pub fn build_hidpp_frame(
    long: bool,
    dev_idx: u8,
    feat_idx: u8,
    func: u8,
    sw_id: u8,
    params: &[u8],
) -> Vec<u8> {
    let (rid, len) = if long {
        (RID_LONG, LONG_LEN)
    } else {
        (RID_SHORT, SHORT_LEN)
    };
    let mut buf = vec![0u8; len];
    buf[0] = rid;
    buf[1] = dev_idx;
    buf[2] = feat_idx;
    buf[3] = ((func & 0x0F) << 4) | (sw_id & 0x0F);
    let max_p = len - 4;
    let copy = params.len().min(max_p);
    buf[4..4 + copy].copy_from_slice(&params[..copy]);
    buf
}

/// Builds a unified cache key preferring `0x0003` UnitID -> receiver serial -> remembered UnitID
/// -> deterministic fallback `046d_<pid>_s<slot>` (or `046d_<pid>` for direct USB `0xFF`).
pub fn resolve_unified_key(
    pid: u16,
    slot: u8,
    unit_id_hex: Option<&str>,
    pairing_serial: Option<u32>,
    remembered_hex: Option<&str>,
) -> String {
    if let Some(u) = unit_id_hex.filter(|s| !s.is_empty()) {
        return format!("logi_{}", u.to_ascii_lowercase());
    }
    if let Some(ser) = pairing_serial.filter(|&s| s != 0) {
        return format!("logi_{ser:08x}");
    }
    if let Some(rem) = remembered_hex.filter(|s| !s.is_empty()) {
        return format!("logi_{}", rem.to_ascii_lowercase());
    }
    if slot == 0xFF {
        format!("046d_{pid:04x}")
    } else {
        format!("046d_{pid:04x}_s{slot}")
    }
}

/// Dual-channel HID++ transport matching Windows split `0xFF00:0x0001` (7B) & `0xFF00:0x0002` (20B).
struct HidppTransport {
    short: Option<HidHandle>,
    long: Option<HidHandle>,
}

impl HidppTransport {
    fn open(primary: &HidCollection, all_colls: &[HidCollection]) -> Option<Self> {
        let sib_key = primary.physical_sibling_key();
        let mut short_coll = None;
        let mut long_coll = None;
        for c in all_colls {
            if c.vid != primary.vid || c.pid != primary.pid || c.physical_sibling_key() != sib_key {
                continue;
            }
            if c.usage_page == 0xFF00 && c.usage == 0x0001 && c.output_len >= 7 && c.input_len >= 7
            {
                short_coll = Some(c);
            } else if ((c.usage_page == 0xFF00 && c.usage == 0x0002) || c.usage_page == 0xFF43)
                && c.output_len >= 20
                && c.input_len >= 20
            {
                long_coll = Some(c);
            }
        }
        if long_coll.is_none() && primary.output_len >= 20 && primary.input_len >= 20 {
            long_coll = Some(primary);
        }
        if short_coll.is_none()
            && primary.usage_page == 0xFF00
            && primary.usage == 0x0001
            && primary.output_len >= 7
        {
            short_coll = Some(primary);
        }
        let long = long_coll.and_then(|c| HidHandle::open_rw(c).ok());
        let short = short_coll.and_then(|c| HidHandle::open_rw(c).ok());
        if long.is_none() && short.is_none() {
            return None;
        }
        Some(Self { short, long })
    }

    /// Sends one HID++ 2.0 request on the exact handle matching the frame length (20B `0x11`
    /// preferred when available, otherwise 7B `0x10` when `params.len() <= 3`).
    fn call_20(
        &self,
        dev_idx: u8,
        feat_idx: u8,
        func: u8,
        params: &[u8],
        timeout_ms: u64,
    ) -> Option<(Vec<u8>, RawFrame)> {
        let use_long = self.long.is_some() || params.len() > 3;
        let handle = if use_long {
            self.long.as_ref()?
        } else {
            self.short.as_ref()?
        };
        let sw_id = next_sw_id();
        let req = build_hidpp_frame(use_long, dev_idx, feat_idx, func, sw_id, params);
        // Ensure transmit length strictly respects the opened handle's output_len!
        if req.len() > handle.output_len() || handle.input_len() < 7 {
            return None;
        }
        handle.flush();
        handle.write_report(&req, 350).ok()?;

        let expected_b3 = ((func & 0x0F) << 4) | (sw_id & 0x0F);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let rem = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(u32::MAX as u128) as u32;
            let frame = match handle.read_report(rem.max(1)) {
                Ok(f) => f,
                Err(HidError::Timeout) => return None,
                Err(_) => return None,
            };
            if frame.len() < 5 {
                continue;
            }
            if frame[1] != dev_idx {
                continue;
            }
            // HID++ 1.0 or 2.0 explicit error reply -> fail fast (never block other slots!)
            if (frame[2] == 0x8F || frame[2] == 0xFF)
                && frame.len() >= 6
                && frame[3] == feat_idx
                && frame[4] == expected_b3
            {
                return None;
            }
            if frame[2] == feat_idx && frame[3] == expected_b3 {
                let rf = RawFrame::from_slice(&frame);
                return Some((frame[4..].to_vec(), rf));
            }
        }
    }

    /// Reads one HID++ 1.0 receiver register (`0x83` long / `0x81` short on `dev_idx = 0xFF`) for
    /// Unifying / Bolt / Lightspeed pairing discovery (`0xB5`).
    fn read_receiver_reg(&self, sub_id: u8, reg: u8, arg0: u8) -> Option<Vec<u8>> {
        let (handle, long) = if let Some(ref l) = self.long {
            (l, true)
        } else {
            (self.short.as_ref()?, false)
        };
        let len = if long { LONG_LEN } else { SHORT_LEN };
        let mut req = vec![0u8; len];
        req[0] = if long { RID_LONG } else { RID_SHORT };
        req[1] = 0xFF;
        req[2] = sub_id;
        req[3] = reg;
        req[4] = arg0;
        handle.flush();
        handle.write_report(&req, 250).ok()?;

        let deadline = Instant::now() + Duration::from_millis(250);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let rem = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(u32::MAX as u128) as u32;
            let frame = handle.read_report(rem.max(1)).ok()?;
            if frame.len() < 7 || frame[1] != 0xFF {
                continue;
            }
            if frame[2] == 0x8F && frame[3] == sub_id && frame[4] == reg {
                return None;
            }
            if frame[2] == sub_id && frame[3] == reg && frame[4] == arg0 {
                return Some(frame[4..].to_vec());
            }
        }
    }

    fn feature_index(&self, dev_idx: u8, feature_id: u16) -> u8 {
        let [hi, lo] = feature_id.to_be_bytes();
        self.call_20(dev_idx, 0x00, 0x00, &[hi, lo], 300)
            .and_then(|(p, _)| p.first().copied())
            .unwrap_or(0)
    }

    fn ping_20(&self, dev_idx: u8, timeout_ms: u64) -> bool {
        let _ = FEAT_ROOT;
        self.call_20(dev_idx, 0x00, 0x01, &[0x00, 0x00, 0x5A], timeout_ms)
            .is_some_and(|(p, _)| p.len() >= 3 && p[0] >= 2)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingDeviceKind {
    Mouse,
    Keyboard,
    Other,
}

/// Classifies Unifying/Lightspeed/Bolt `0xB5` pairing device-type code.
pub const fn classify_pairing_kind(code: u8) -> PairingDeviceKind {
    match code & 0x0F {
        0x02 | 0x08 => PairingDeviceKind::Mouse,
        0x01 | 0x04 => PairingDeviceKind::Keyboard,
        _ => PairingDeviceKind::Other,
    }
}

/// Classifies HID++ 2.0 `0x0005` `getDeviceType` code.
pub const fn classify_hidpp20_type(code: u8) -> PairingDeviceKind {
    match code {
        0x03..=0x05 => PairingDeviceKind::Mouse,
        0x00 | 0x02 => PairingDeviceKind::Keyboard,
        _ => PairingDeviceKind::Other,
    }
}

#[derive(Clone, Copy, Debug)]
struct ReceiverSlotInfo {
    slot: u8,
    kind: PairingDeviceKind,
    serial: Option<u32>,
}

fn discover_receiver_slots(t: &HidppTransport, bolt: bool) -> Option<Vec<ReceiverSlotInfo>> {
    let mut out = Vec::new();
    let mut any_reg_answered = false;
    for slot in 1..=6u8 {
        if bolt {
            // Bolt receiver register 0xB5, arg 0x50 + slot
            if let Some(p) = t.read_receiver_reg(0x83, 0xB5, 0x50 + slot)
                && p.len() >= 10
            {
                any_reg_answered = true;
                let wpid = u16::from_le_bytes([p[2], p[3]]);
                if wpid == 0 {
                    continue;
                }
                let kind = classify_pairing_kind(p[1]);
                let serial = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
                out.push(ReceiverSlotInfo {
                    slot,
                    kind,
                    serial: (serial != 0).then_some(serial),
                });
            }
        } else {
            // Unifying / Lightspeed register 0xB5: 0x20+(slot-1) info, 0x30+(slot-1) serial
            if let Some(p) = t.read_receiver_reg(0x83, 0xB5, 0x20 + (slot - 1))
                && p.len() >= 8
            {
                any_reg_answered = true;
                let wpid = u16::from_be_bytes([p[2], p[3]]);
                if wpid == 0 {
                    continue;
                }
                let kind = classify_pairing_kind(p[7]);
                let serial = t
                    .read_receiver_reg(0x83, 0xB5, 0x30 + (slot - 1))
                    .filter(|sp| sp.len() >= 5)
                    .map(|sp| u32::from_be_bytes([sp[1], sp[2], sp[3], sp[4]]))
                    .filter(|&s| s != 0);
                out.push(ReceiverSlotInfo { slot, kind, serial });
            }
        }
    }
    any_reg_answered.then_some(out)
}

/// Parses `0x1004` Unified Battery `get_status` (func 1) payload.
pub fn parse_unified_battery_1004(p: &[u8], raw: Option<RawFrame>) -> Option<BatteryInfo> {
    if p.len() < 3 {
        return None;
    }
    let soc = p[0];
    let level_mask = p[1];
    let status = p[2];
    let pct = if (1..=100).contains(&soc) {
        soc
    } else if level_mask != 0 {
        if (level_mask & 8) != 0 {
            100
        } else if (level_mask & 4) != 0 {
            60
        } else if (level_mask & 2) != 0 {
            20
        } else {
            5
        }
    } else {
        return None;
    };
    let charging = matches!(status, 1..=3);
    Some(BatteryInfo {
        online: true,
        percent: Some(pct),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: raw,
        raw_online: None,
    })
}

/// Parses `0x1001` Battery Voltage (func 0) payload with Li-ion curve conversion.
pub fn parse_battery_voltage_1001(p: &[u8], raw: Option<RawFrame>) -> Option<BatteryInfo> {
    if p.len() < 3 {
        return None;
    }
    let mv = u16::from_be_bytes([p[0], p[1]]);
    if !(2500..=4600).contains(&mv) {
        return None;
    }
    let charging = (p[2] & 0x80) != 0;
    let pct = li_ion_voltage_percent(mv);
    Some(BatteryInfo {
        online: true,
        percent: Some(pct),
        voltage_percent: Some(pct),
        charging: Some(charging),
        voltage_mv: Some(mv),
        device_addr: None,
        detected_model: None,
        raw_battery: raw,
        raw_online: None,
    })
}

/// Parses `0x1000` Battery Level Status (func 0) payload.
pub fn parse_battery_status_1000(p: &[u8], raw: Option<RawFrame>) -> Option<BatteryInfo> {
    if p.len() < 3 {
        return None;
    }
    let st = p[2];
    let charging = (1..=4).contains(&st);
    let mut pct = p[0];
    if pct == 0 && st == 3 {
        pct = 100;
    }
    if pct > 100 || (!charging && pct == 0) {
        return None;
    }
    Some(BatteryInfo {
        online: true,
        percent: Some(pct),
        voltage_percent: None,
        charging: Some(charging),
        voltage_mv: None,
        device_addr: None,
        detected_model: None,
        raw_battery: raw,
        raw_online: None,
    })
}

/// Reads battery in strict fallback priority: `0x1004` -> `0x1001` -> `0x1000`.
fn read_battery_20(t: &HidppTransport, dev_idx: u8) -> Option<BatteryInfo> {
    let f_1004 = t.feature_index(dev_idx, FEAT_UNIFIED_BATTERY);
    if f_1004 != 0
        && let Some((p, rf)) = t.call_20(dev_idx, f_1004, 1, &[], 350)
        && let Some(bat) = parse_unified_battery_1004(&p, Some(rf))
    {
        return Some(bat);
    }
    let f_1001 = t.feature_index(dev_idx, FEAT_BATTERY_VOLTAGE);
    if f_1001 != 0
        && let Some((p, rf)) = t.call_20(dev_idx, f_1001, 0, &[], 350)
        && let Some(bat) = parse_battery_voltage_1001(&p, Some(rf))
    {
        return Some(bat);
    }
    let f_1000 = t.feature_index(dev_idx, FEAT_BATTERY_STATUS);
    if f_1000 != 0
        && let Some((p, rf)) = t.call_20(dev_idx, f_1000, 0, &[], 350)
        && let Some(bat) = parse_battery_status_1000(&p, Some(rf))
    {
        return Some(bat);
    }
    None
}

fn read_unit_id_0003(t: &HidppTransport, dev_idx: u8) -> Option<String> {
    let f = t.feature_index(dev_idx, FEAT_DEVICE_INFO);
    if f == 0 {
        return None;
    }
    let (p, _) = t.call_20(dev_idx, f, 0, &[], 300)?;
    if p.len() < 5 || (p[1] | p[2] | p[3] | p[4]) == 0 {
        return None;
    }
    Some(format!("{:02x}{:02x}{:02x}{:02x}", p[1], p[2], p[3], p[4]))
}

fn read_name_and_kind_0005(t: &HidppTransport, dev_idx: u8) -> (Option<String>, PairingDeviceKind) {
    let f = t.feature_index(dev_idx, FEAT_DEVICE_NAME);
    if f == 0 {
        return (None, PairingDeviceKind::Other);
    }
    let mut name = None;
    if let Some((p, _)) = t.call_20(dev_idx, f, 0, &[], 300)
        && let Some(&total_len) = p.first()
        && total_len > 0
        && total_len <= 64
    {
        let mut bytes = Vec::with_capacity(usize::from(total_len));
        while bytes.len() < usize::from(total_len) {
            let Some((chunk, _)) = t.call_20(dev_idx, f, 1, &[bytes.len() as u8], 300) else {
                break;
            };
            if chunk.is_empty() {
                break;
            }
            let take = chunk.len().min(usize::from(total_len) - bytes.len());
            if let Some(nul) = chunk[..take].iter().position(|&b| b == 0) {
                bytes.extend_from_slice(&chunk[..nul]);
                break;
            }
            bytes.extend_from_slice(&chunk[..take]);
        }
        let s = String::from_utf8_lossy(&bytes).trim().to_string();
        if !s.is_empty() {
            let prefixed = if s.starts_with("Logitech") {
                s
            } else {
                format!("Logitech {s}")
            };
            name = Some(prefixed);
        }
    }
    let kind = t
        .call_20(dev_idx, f, 2, &[], 300)
        .and_then(|(p, _)| p.first().copied())
        .map(classify_hidpp20_type)
        .unwrap_or(PairingDeviceKind::Other);
    (name, kind)
}

/// Decodes HID++ `0x8060` Report Rate bitmap (bit `i` = `i + 1` ms interval -> `1000 / (i + 1)` Hz).
pub fn decode_report_rate_bitmap(bitmap: u8) -> Vec<u16> {
    let mut rates = Vec::new();
    for bit in 0..8u8 {
        if (bitmap & (1 << bit)) != 0 {
            let hz = 1000 / u16::from(bit + 1);
            if matches!(hz, 125 | 250 | 500 | 1000) && !rates.contains(&hz) {
                rates.push(hz);
            }
        }
    }
    rates.sort_unstable();
    rates
}

/// Decodes HID++ `0x2201`/`0x2202` DPI list (`0xE000 | step` range descriptors) into `(min, max, step)`.
pub fn parse_dpi_bounds(bytes: &[u8]) -> Option<(u32, u32, u32)> {
    let mut min_v = u32::MAX;
    let mut max_v = 0u32;
    let mut step_v = 50u32;
    let words: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_be_bytes(c))
        .take_while(|&w| w != 0)
        .collect();
    for &w in &words {
        if (w >> 13) == 0b111 {
            let s = u32::from(w & 0x1FFF);
            if s > 0 {
                step_v = s;
            }
        } else {
            let v = u32::from(w);
            min_v = min_v.min(v);
            max_v = max_v.max(v);
        }
    }
    (max_v >= min_v && max_v >= 100).then_some((min_v, max_v, step_v))
}

fn read_driver_info_20(t: &HidppTransport, dev_idx: u8) -> DriverInfo {
    let mut info = DriverInfo::default();

    // 1. CRITICAL SAFETY GUARD: check `0x8100` Onboard Profiles mode (`func 2 getMode`).
    // NEVER switch to Host mode! If `mode == 0x01`, mark `logi_onboard_locked = true`.
    let f_8100 = t.feature_index(dev_idx, FEAT_ONBOARD_PROFILES);
    if f_8100 != 0
        && let Some((p, _)) = t.call_20(dev_idx, f_8100, 2, &[], 300)
        && p.first().copied() == Some(ONBOARD_MODE_ONBOARD)
    {
        info.logi_onboard_locked = true;
    }

    // 2. Adjustable DPI (`0x2201` or `0x2202` Extended)
    let (f_dpi, ext_dpi) = match t.feature_index(dev_idx, FEAT_ADJUSTABLE_DPI) {
        0 => (t.feature_index(dev_idx, FEAT_EXT_ADJUSTABLE_DPI), true),
        f => (f, false),
    };
    if f_dpi != 0 {
        info.logi_dpi_extended = ext_dpi;
        let read_fn = if ext_dpi { 5 } else { 2 };
        if let Some((p, _)) = t.call_20(dev_idx, f_dpi, read_fn, &[0], 300)
            && p.len() >= 5
        {
            let cur = u16::from_be_bytes([p[1], p[2]]);
            let def = u16::from_be_bytes([p[3], p[4]]);
            let dpi = if cur != 0 { cur } else { def };
            if (100..=50_000).contains(&dpi) {
                info.active_dpi = Some(u32::from(dpi));
                info.active_dpi_stage = Some(1);
            }
        }
        // Query first DPI list page for min/max/step
        let (list_fn, skip) = if ext_dpi { (2, 3) } else { (1, 1) };
        if let Some((p, _)) = t.call_20(dev_idx, f_dpi, list_fn, &[0, 0, 0], 300)
            && p.len() > skip
            && let Some((mn, mx, st)) = parse_dpi_bounds(&p[skip..])
        {
            info.logi_dpi_min = Some(mn);
            info.logi_dpi_max = Some(mx);
            info.logi_dpi_step = Some(st);
        }
    }

    // 3. Report Rate (`0x8060` legacy or `0x8061` extended)
    let f_rr = t.feature_index(dev_idx, FEAT_REPORT_RATE);
    if f_rr != 0 {
        if let Some((p, _)) = t.call_20(dev_idx, f_rr, 0, &[], 300)
            && let Some(&bits) = p.first()
        {
            info.logi_report_rates = decode_report_rate_bitmap(bits);
        }
        if let Some((p, _)) = t.call_20(dev_idx, f_rr, 1, &[], 300)
            && let Some(&ms) = p.first()
            && ms > 0
            && ms <= 8
        {
            info.polling_rate_hz = Some(1000 / u16::from(ms));
        }
    } else {
        let f_ext_rr = t.feature_index(dev_idx, FEAT_EXT_REPORT_RATE);
        if f_ext_rr != 0
            && let Some((p, _)) = t.call_20(dev_idx, f_ext_rr, 1, &[], 300)
            && let Some(&code) = p.first()
        {
            // Extended report rate codes: 0=125, 1=250, 2=500, 3=1000, 4=2000, 5=4000, 6=8000
            let hz = match code {
                0 => Some(125),
                1 => Some(250),
                2 => Some(500),
                3 => Some(1000),
                4 => Some(2000),
                5 => Some(4000),
                6 => Some(8000),
                _ => None,
            };
            info.polling_rate_hz = hz;
        }
    }

    info
}

/// Multi-slot Logitech HID++ 2.0 endpoint poller (handles wired `0xFF`, Bolt/Unifying/Lightspeed
/// receivers `1..=6`, mouse-only filtering, unified `0x0003` keys, and sleeping slot preservation).
pub fn poll_endpoint_devices(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    fetch_driver: bool,
) -> Vec<PolledSlot> {
    let Some(t) = HidppTransport::open(coll, all_colls) else {
        return Vec::new();
    };
    let phys_key = coll.physical_sibling_key();
    let is_receiver = spec.connection == ConnectionMode::Wireless && is_known_receiver(spec.pid);
    let bolt = is_bolt_receiver(spec.pid);

    let discovered_slots = if is_receiver {
        discover_receiver_slots(&t, bolt)
    } else {
        None
    };

    let targets: Vec<(u8, Option<ReceiverSlotInfo>)> = if let Some(ref slots) = discovered_slots {
        slots
            .iter()
            .filter(|s| s.kind != PairingDeviceKind::Keyboard)
            .map(|&s| (s.slot, Some(s)))
            .collect()
    } else if !is_receiver {
        vec![(0xFF, None)]
    } else {
        // Dedicated Lightspeed single-mouse receiver (e.g. G Pro X / Superlight): slot 1 first,
        // fallback 2..=6 if merged with a keyboard.
        vec![
            (1, None),
            (2, None),
            (3, None),
            (4, None),
            (5, None),
            (6, None),
        ]
    };

    let mut results = Vec::new();
    for (slot_idx, slot_meta) in targets {
        let alive = t.ping_20(slot_idx, 350);
        if !alive {
            // If the receiver explicitly confirmed a paired Mouse on this slot, emit a sleeping
            // `PolledSlot` so cached battery stays visible and is never wiped!
            if let Some(meta) = slot_meta
                && meta.kind == PairingDeviceKind::Mouse
            {
                let rem = lookup_remembered_unit(&phys_key, slot_idx);
                let key =
                    resolve_unified_key(spec.pid, slot_idx, None, meta.serial, rem.as_deref());
                results.push(PolledSlot {
                    device_index: slot_idx,
                    canonical_key: Some(key),
                    dynamic_name: None,
                    battery: Ok(BatteryInfo::offline(None, None, None)),
                    driver: None,
                });
            }
            continue;
        }

        let (dyn_name, kind_20) = read_name_and_kind_0005(&t, slot_idx);
        // Strictly filter out keyboards/headsets so we never show a G915/MX Keys as a mouse!
        if kind_20 == PairingDeviceKind::Keyboard {
            continue;
        }
        if slot_meta.is_some_and(|m| m.kind == PairingDeviceKind::Other)
            && kind_20 != PairingDeviceKind::Mouse
        {
            continue;
        }

        let Some(bat) = read_battery_20(&t, slot_idx) else {
            continue;
        };
        let unit_hex = read_unit_id_0003(&t, slot_idx);
        if let Some(ref u) = unit_hex {
            remember_slot_unit(&phys_key, slot_idx, u);
        }
        let rem = lookup_remembered_unit(&phys_key, slot_idx);
        let key = resolve_unified_key(
            spec.pid,
            slot_idx,
            unit_hex.as_deref(),
            slot_meta.and_then(|m| m.serial),
            rem.as_deref(),
        );

        let driver = if fetch_driver {
            let mut info = read_driver_info_20(&t, slot_idx);
            info.dynamic_model_name = dyn_name.clone();
            let caps = write_capabilities(spec, &info);
            Some((info, caps))
        } else {
            None
        };

        results.push(PolledSlot {
            device_index: slot_idx,
            canonical_key: Some(key),
            dynamic_name: dyn_name,
            battery: Ok(bat),
            driver,
        });
    }

    results
}

pub fn align_dpi(dpi: u32) -> u32 {
    let clamped = dpi.clamp(100, 44_000);
    ((clamped + 25) / 50 * 50).clamp(100, 44_000)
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

/// Computes Logitech HID++ 2.0 capabilities with strict `0x8100` Onboard Profile Mode protection!
pub fn write_capabilities(_spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    if info.logi_onboard_locked {
        // CRITICAL: Never switch to Host mode behind the user's back; keep read-only with notice!
        return WriteCaps {
            writable: false,
            readonly_notice: Some(ReadOnlyNotice::OnboardProfileMode),
            ..WriteCaps::default()
        };
    }
    let can_dpi = info.active_dpi.is_some();
    let has_rates = !info.logi_report_rates.is_empty();
    if !can_dpi && !has_rates {
        return WriteCaps {
            writable: false,
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    let step = info.logi_dpi_step.unwrap_or(50).clamp(1, 50);
    WriteCaps {
        writable: true,
        can_edit_dpi: can_dpi,
        dpi_min: info.logi_dpi_min.unwrap_or(100),
        dpi_max: info.logi_dpi_max.unwrap_or(32_000),
        dpi_button_step: if step <= 10 { 10 } else { 50 },
        dpi_fine_step: (step == 1).then_some(1),
        polling_rates: info.logi_report_rates.clone(),
        lod_tenths_mm: Vec::new(),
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
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    if info.logi_onboard_locked {
        return Err(ProtocolError::Unsupported(
            "Logitech mouse is in Onboard Memory Mode (0x8100); writes locked to avoid switching to Host mode",
        ));
    }
    let _ = spec;
    match param {
        WriteParam::DpiStageValue { dpi, .. } => {
            let min_d = info.logi_dpi_min.unwrap_or(100);
            let max_d = info.logi_dpi_max.unwrap_or(32_000);
            let aligned = align_dpi(dpi).clamp(min_d, max_d) as u16;
            let [hi, lo] = aligned.to_be_bytes();
            let frame = if info.logi_dpi_extended {
                build_hidpp_frame(true, 0x01, 0x00, 6, SW_IDS[0], &[0, hi, lo, hi, lo, 0])
            } else {
                build_hidpp_frame(true, 0x01, 0x00, 3, SW_IDS[0], &[0, hi, lo])
            };
            Ok(PlannedWrite {
                summary: format!(
                    "Logitech HID++ DPI -> {aligned} ({})",
                    if info.logi_dpi_extended {
                        "0x2202 fn6"
                    } else {
                        "0x2201 fn3"
                    }
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            if !info.logi_report_rates.contains(&hz) || hz == 0 || !1000u16.is_multiple_of(hz) {
                return Err(ProtocolError::InvalidParam(
                    "unsupported Logitech report rate",
                ));
            }
            let ms = (1000 / hz) as u8;
            let frame = build_hidpp_frame(true, 0x01, 0x00, 2, SW_IDS[0], &[ms]);
            Ok(PlannedWrite {
                summary: format!("Logitech HID++ Report Rate -> {hz} Hz ({ms} ms, 0x8060 fn2)"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        _ => Err(ProtocolError::Unsupported(
            "parameter not writable on Logitech HID++",
        )),
    }
}

pub fn write_param_and_readback_slot(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    device_index: u8,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let report = write_param_with_trace_slot(coll, all_colls, spec, device_index, info, param)?;
    if report.ack_error.is_some() {
        return Err(ProtocolError::WriteFailed {
            stage: "ack",
            detail: "Logitech HID++ write rejected",
        });
    }
    report.readback_info.ok_or(ProtocolError::WriteFailed {
        stage: "readback",
        detail: "Logitech HID++ readback failed",
    })
}

pub fn write_param_with_trace_slot(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    device_index: u8,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    let Some(t) = HidppTransport::open(coll, all_colls) else {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "cannot open HID++ channel",
        });
    };
    let dev_idx = if device_index == 0 {
        0xFF
    } else {
        device_index
    };
    if !t.ping_20(dev_idx, 400) {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "mouse offline or asleep",
        });
    }

    // Re-check 0x8100 Onboard Profiles LIVE right before writing (never blindly write!).
    let f_8100 = t.feature_index(dev_idx, FEAT_ONBOARD_PROFILES);
    if f_8100 != 0
        && let Some((p, _)) = t.call_20(dev_idx, f_8100, 2, &[], 300)
        && p.first().copied() == Some(ONBOARD_MODE_ONBOARD)
    {
        return Err(ProtocolError::Unsupported(
            "Logitech mouse is in Onboard Memory Mode (0x8100); refusing to switch to Host mode",
        ));
    }

    let planned = plan_write(spec, info, param)?;
    let mut steps = Vec::new();
    let mut ack_error = None;

    match param {
        WriteParam::DpiStageValue { dpi, .. } => {
            let min_d = info.logi_dpi_min.unwrap_or(100);
            let max_d = info.logi_dpi_max.unwrap_or(32_000);
            let aligned = align_dpi(dpi).clamp(min_d, max_d) as u16;
            let [hi, lo] = aligned.to_be_bytes();
            let (f_dpi, ext) = match t.feature_index(dev_idx, FEAT_ADJUSTABLE_DPI) {
                0 => (t.feature_index(dev_idx, FEAT_EXT_ADJUSTABLE_DPI), true),
                f => (f, false),
            };
            if f_dpi == 0 {
                return Err(ProtocolError::Unsupported("DPI feature not present"));
            }
            let (func, params): (u8, Vec<u8>) = if ext {
                // Preserve LOD byte from live read (`now[9]`).
                let lod = t
                    .call_20(dev_idx, f_dpi, 5, &[0], 300)
                    .and_then(|(p, _)| p.get(9).copied())
                    .unwrap_or(0);
                (6, vec![0, hi, lo, hi, lo, lod])
            } else {
                (3, vec![0, hi, lo])
            };
            let tx_raw = RawFrame::from_slice(&build_hidpp_frame(
                true, dev_idx, f_dpi, func, SW_IDS[0], &params,
            ));
            let res = t.call_20(dev_idx, f_dpi, func, &params, 400);
            let ok = res.is_some();
            if !ok {
                ack_error = Some("HID++ DPI write rejected".to_string());
            }
            steps.push(WriteTraceStep {
                tx: tx_raw,
                rx_frames: res.map(|(_, rf)| vec![(20, rf)]).unwrap_or_default(),
                ack_matched: ok,
                attempts: 1,
            });
        }
        WriteParam::PollingRateHz(hz) => {
            let f_rr = t.feature_index(dev_idx, FEAT_REPORT_RATE);
            if f_rr == 0 {
                return Err(ProtocolError::Unsupported("0x8060 Report Rate not present"));
            }
            let ms = (1000 / hz) as u8;
            let tx_raw =
                RawFrame::from_slice(&build_hidpp_frame(true, dev_idx, f_rr, 2, SW_IDS[0], &[ms]));
            let res = t.call_20(dev_idx, f_rr, 2, &[ms], 400);
            let ok = res.is_some();
            if !ok {
                ack_error = Some("HID++ Report Rate write rejected".to_string());
            }
            steps.push(WriteTraceStep {
                tx: tx_raw,
                rx_frames: res.map(|(_, rf)| vec![(20, rf)]).unwrap_or_default(),
                ack_matched: ok,
                attempts: 1,
            });
        }
        _ => return Err(ProtocolError::Unsupported("unsupported Logitech write")),
    }

    let readback = read_driver_info_20(&t, dev_idx);
    let readback_matched = ack_error.is_none();
    Ok(WriteTraceReport {
        planned,
        steps,
        ack_error,
        readback_info: Some(readback),
        readback_matched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ProtocolKind, SensorKind, VID_LOGITECH};

    #[test]
    fn parses_1004_1001_1000_battery_and_unified_keys() {
        // 0x1004 Unified Battery: 87%, charging
        let b1004 = parse_unified_battery_1004(&[87, 0x04, 0x01], None).unwrap();
        assert_eq!(b1004.percent, Some(87));
        assert_eq!(b1004.charging, Some(true));

        // 0x1001 Battery Voltage: 3989 mV -> 80%, discharging
        let [hi, lo] = 3989u16.to_be_bytes();
        let b1001 = parse_battery_voltage_1001(&[hi, lo, 0x00], None).unwrap();
        assert_eq!(b1001.voltage_mv, Some(3989));
        assert_eq!(b1001.percent, Some(80));
        assert_eq!(b1001.charging, Some(false));

        // 0x1000 Battery Status: 55%, discharging
        let b1000 = parse_battery_status_1000(&[55, 0x00, 0x00], None).unwrap();
        assert_eq!(b1000.percent, Some(55));
        assert_eq!(b1000.charging, Some(false));

        // Unified wired (0xC09B, 0xFF) & wireless (0xC547, slot 1) share identical `logi_<unit>` key!
        let k_wired = resolve_unified_key(0xC09B, 0xFF, Some("A1B2C3D4"), None, None);
        let k_dongle = resolve_unified_key(0xC547, 1, None, Some(0xA1B2C3D4), None);
        assert_eq!(k_wired, "logi_a1b2c3d4");
        assert_eq!(k_wired, k_dongle);

        // Fallback when UnitID/serial absent
        assert_eq!(
            resolve_unified_key(0xC548, 2, None, None, None),
            "046d_c548_s2"
        );
    }

    #[test]
    fn enforces_0x8100_onboard_profile_lock_and_filters_keyboards() {
        assert_eq!(classify_pairing_kind(0x02), PairingDeviceKind::Mouse);
        assert_eq!(classify_pairing_kind(0x01), PairingDeviceKind::Keyboard);
        assert_eq!(classify_hidpp20_type(0x03), PairingDeviceKind::Mouse);
        assert_eq!(classify_hidpp20_type(0x00), PairingDeviceKind::Keyboard);

        let spec = DeviceSpec {
            vid: VID_LOGITECH,
            pid: 0xC547,
            default_name: "Logitech LIGHTSPEED Receiver",
            brand: Brand::Logitech,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Logitech,
            default_sensor: SensorKind::Native,
        };

        // Onboard mode (0x8100 = 1) MUST stay strictly read-only with OnboardProfileMode notice!
        let onboard_info = DriverInfo {
            active_dpi: Some(1600),
            active_dpi_stage: Some(1),
            polling_rate_hz: Some(1000),
            logi_onboard_locked: true,
            logi_report_rates: vec![125, 250, 500, 1000],
            ..Default::default()
        };
        let caps_locked = write_capabilities(&spec, &onboard_info);
        assert!(!caps_locked.writable);
        assert_eq!(
            caps_locked.readonly_notice,
            Some(ReadOnlyNotice::OnboardProfileMode)
        );
        assert!(
            plan_write(
                &spec,
                &onboard_info,
                WriteParam::DpiStageValue { stage: 1, dpi: 800 }
            )
            .is_err()
        );

        // Host/session mode allows verified DPI & 0x8060 Report Rate writes
        let mut host_info = onboard_info;
        host_info.logi_onboard_locked = false;
        let caps_open = write_capabilities(&spec, &host_info);
        assert!(caps_open.writable);
        assert!(caps_open.can_edit_dpi);
        assert_eq!(caps_open.polling_rates, vec![125, 250, 500, 1000]);
        assert!(
            plan_write(
                &spec,
                &host_info,
                WriteParam::DpiStageValue { stage: 1, dpi: 800 }
            )
            .is_ok()
        );
        assert!(plan_write(&spec, &host_info, WriteParam::PollingRateHz(500)).is_ok());
    }
}
