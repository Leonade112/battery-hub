//! ASUS ROG / TUF native HID protocol (`VID 0x0B05`).
//!
//! Covers 3 strictly separated transport paths:
//! 1. **Standard USB / Dedicated 2.4G Receiver** (`MI_00`, `UsagePage >= 0xFF00`, 65B Report `0x00`):
//!    - Modern 1% models (`Harpe Ace Aim Lab`, `Harpe Ace Mini`, `Gladius III Aimpoint`, `Keris II`, etc.)
//!    - Legacy 25%-step models (`Chakram`, `Keris Wireless`, `Pugio II`, `Strix Impact II`, read-only).
//! 2. **ROG OMNI Multi-Device Receiver (`0B05:1ACE`)** (`MI_02`):
//!    - `col01` Report `0x01` (`01 A0 00 00`) enumerates paired PIDs; strictly filters to known ROG
//!      mouse PIDs and ignores ROG keyboards on `col02`.
//!    - `col03` Report `0x03` communicates with the paired mouse (`03 12 07` battery, `03 12 xx` / `03 51 xx`).
//! 3. **SpeedNova 8K Receiver (`0B05:1AD0`, Harpe II Ace)** (`MI_02 col03`, Report `0x03`):
//!    - Strictly read-only (`ReadOnlySubmodel`) in this release.
//!
//! Verified writes (with `50 03` commit + read-back verification) are enabled ONLY for explicitly
//! verified modern models (`Harpe Ace Mini`, `Harpe Ace Aim Lab`, `Gladius III Aimpoint`), with
//! polling rate capped at `<= 1000 Hz` so unverified 8K booster bytes are never written.

use std::thread;
use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidHandle};
use crate::protocol::{
    BatteryInfo, DriverInfo, PlannedWrite, PolledSlot, ProtocolError, RawFrame, ReadOnlyNotice,
    WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep,
};
use crate::registry::{ConnectionMode, DeviceSpec, VID_ASUS_ROG};

pub const PID_OMNI_RECEIVER: u16 = 0x1ACE;
pub const PID_SPEEDNOVA_8K: u16 = 0x1AD0;

const RID_DIRECT: u8 = 0x00;
const RID_OMNI_PAIRS: u8 = 0x01;
const RID_OMNI_MOUSE: u8 = 0x03;

const POLLING_RATES_ALL: [u16; 7] = [125, 250, 500, 1000, 2000, 4000, 8000];
const POLLING_RATES_VERIFIED_WRITABLE: [u16; 4] = [125, 250, 500, 1000];
const DEBOUNCE_MS_PRESETS: [u8; 6] = [12, 16, 20, 24, 28, 32];
const SLEEP_MINUTES_TABLE: [u16; 5] = [1, 2, 3, 5, 10];
const SLEEP_NEVER_CODE: u8 = 0xFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryScale {
    Percent,
    Steps25,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsusModelMeta {
    pub name: &'static str,
    pub canonical_pid: u16,
    pub scale: BatteryScale,
    pub verified_rw: bool,
    pub max_dpi: u32,
    pub has_debounce: bool,
    pub has_power_config: bool,
    pub has_dpi_colors: bool,
}

/// Resolves known ROG mouse metadata by mouse/receiver PID (returns `None` for ROG keyboards!).
pub const fn lookup_mouse_meta(pid: u16) -> Option<AsusModelMeta> {
    Some(match pid {
        // Verified RW modern models
        0x1B63 | 0x1B65 => AsusModelMeta {
            name: "ROG Harpe Ace Mini",
            canonical_pid: 0x1B65,
            scale: BatteryScale::Percent,
            verified_rw: true,
            max_dpi: 42_000,
            has_debounce: false,
            has_power_config: true,
            has_dpi_colors: true,
        },
        0x1A92 | 0x1A94 => AsusModelMeta {
            name: "ROG Harpe Ace Aim Lab Edition",
            canonical_pid: 0x1A94,
            scale: BatteryScale::Percent,
            verified_rw: true,
            max_dpi: 36_000,
            has_debounce: true,
            has_power_config: false,
            has_dpi_colors: true,
        },
        0x1A70 | 0x1A72 => AsusModelMeta {
            name: "ROG Gladius III Aimpoint",
            canonical_pid: 0x1A72,
            scale: BatteryScale::Percent,
            verified_rw: true,
            max_dpi: 36_000,
            has_debounce: true,
            has_power_config: false,
            has_dpi_colors: true,
        },
        // Modern 1% read-only models (including SpeedNova 8K Harpe II Ace)
        0x1AD0 | 0x1C69 => AsusModelMeta {
            name: "ROG Harpe II Ace",
            canonical_pid: 0x1AD0,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 42_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1B67..=0x1B69 => AsusModelMeta {
            name: "ROG Harpe Ace Extreme",
            canonical_pid: 0x1B68,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 42_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1B16 | 0x1B18 | 0x1B1A => AsusModelMeta {
            name: "ROG Keris II Ace",
            canonical_pid: 0x1B18,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 42_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1C0C | 0x1C0E => AsusModelMeta {
            name: "ROG Keris II Origin",
            canonical_pid: 0x1C0E,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 42_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1D4C | 0x1D4E => AsusModelMeta {
            name: "ROG Keris II Origin KJP",
            canonical_pid: 0x1D4E,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 42_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1AD7 => AsusModelMeta {
            name: "ROG Strix Impact III Wireless",
            canonical_pid: 0x1AD7,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 36_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1B0A | 0x1B0C => AsusModelMeta {
            name: "ROG Gladius III Eva 2",
            canonical_pid: 0x1B0C,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 36_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x197D | 0x197F => AsusModelMeta {
            name: "ROG Gladius III Wireless",
            canonical_pid: 0x197F,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 26_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1A18 | 0x1A1A => AsusModelMeta {
            name: "ROG Chakram X",
            canonical_pid: 0x1A1A,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 36_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1A66 | 0x1A68 | 0x1A6A => AsusModelMeta {
            name: "ROG Keris Wireless Aimpoint",
            canonical_pid: 0x1A68,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 36_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1977 | 0x1979 => AsusModelMeta {
            name: "ROG Spatha X",
            canonical_pid: 0x1979,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 19_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x19F4 => AsusModelMeta {
            name: "TUF Gaming M4 Wireless",
            canonical_pid: 0x19F4,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 12_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1A8D => AsusModelMeta {
            name: "TX Gaming Mouse",
            canonical_pid: 0x1A8D,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 12_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1AF3 | 0x1AF5 => AsusModelMeta {
            name: "TX Gaming Mouse Mini",
            canonical_pid: 0x1AF5,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 12_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1C56 | 0x1C57 => AsusModelMeta {
            name: "TUF Gaming Mini Miku",
            canonical_pid: 0x1C57,
            scale: BatteryScale::Percent,
            verified_rw: false,
            max_dpi: 12_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        // Legacy 25%-step wireless models (strictly read-only)
        0x18E3 | 0x18E5 => AsusModelMeta {
            name: "ROG Chakram",
            canonical_pid: 0x18E5,
            scale: BatteryScale::Steps25,
            verified_rw: false,
            max_dpi: 16_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x195E | 0x1960 => AsusModelMeta {
            name: "ROG Keris Wireless",
            canonical_pid: 0x1960,
            scale: BatteryScale::Steps25,
            verified_rw: false,
            max_dpi: 16_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1A57 | 0x1A59 => AsusModelMeta {
            name: "ROG Keris EVA Edition",
            canonical_pid: 0x1A59,
            scale: BatteryScale::Steps25,
            verified_rw: false,
            max_dpi: 16_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1906 | 0x1908 => AsusModelMeta {
            name: "ROG Pugio II",
            canonical_pid: 0x1908,
            scale: BatteryScale::Steps25,
            verified_rw: false,
            max_dpi: 16_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        0x1947 | 0x1949 => AsusModelMeta {
            name: "ROG Strix Impact II Wireless",
            canonical_pid: 0x1949,
            scale: BatteryScale::Steps25,
            verified_rw: false,
            max_dpi: 16_000,
            has_debounce: false,
            has_power_config: false,
            has_dpi_colors: false,
        },
        _ => return None,
    })
}

/// Returns `true` if `pid` is a known ROG keyboard paired on an OMNI receiver (always filtered out).
pub const fn is_known_omni_keyboard_pid(pid: u16) -> bool {
    matches!(
        pid,
        0x1A85 | 0x1C25 | 0x1B42 | 0x1DA4 | 0x1CF1 | 0x1AB0 | 0x1B7A | 0x1B06 | 0x1E5D
    )
}

pub fn canonical_key_for_pid(pid: u16) -> String {
    let base = lookup_mouse_meta(pid).map_or(pid, |m| m.canonical_pid);
    format!("{VID_ASUS_ROG:04x}_{base:04x}")
}

pub fn align_dpi(dpi: u32) -> u32 {
    let clamped = dpi.clamp(50, 42_000);
    ((clamped + 25) / 50 * 50).clamp(50, 42_000)
}

pub fn step_dpi_by(current: u32, delta: i32) -> u32 {
    let aligned = align_dpi(current);
    let step = if delta.unsigned_abs() < 50 {
        if delta < 0 { -50 } else { 50 }
    } else {
        delta
    };
    let next = (i64::from(aligned) + i64::from(step)).clamp(50, 42_000) as u32;
    align_dpi(next)
}

fn path_has_col(coll: &HidCollection, col: u8) -> bool {
    coll.path
        .to_ascii_lowercase()
        .contains(&format!("col{col:02}"))
}

/// Matches the exact ASUS ROG vendor HID collection for direct, OMNI, or SpeedNova endpoints.
pub fn collection_matches(coll: &HidCollection, spec: &DeviceSpec) -> bool {
    if spec.pid == PID_OMNI_RECEIVER {
        return coll.interface == Some(2)
            && coll.input_len >= 8
            && coll.output_len >= 8
            && path_has_col(coll, 1);
    }
    if spec.pid == PID_SPEEDNOVA_8K {
        return coll.interface == Some(2)
            && coll.usage_page >= 0xFF00
            && coll.output_len >= 12
            && path_has_col(coll, 3);
    }
    coll.interface.is_none_or(|i| i == 0)
        && coll.usage_page >= 0xFF00
        && coll.input_len == 65
        && coll.output_len == 65
}

/// Builds a 65-byte ASUS ROG frame (`[report_id, payload...]`).
pub fn build_frame(report_id: u8, payload: &[u8]) -> [u8; 65] {
    let mut out = [0u8; 65];
    out[0] = report_id;
    let n = payload.len().min(64);
    out[1..1 + n].copy_from_slice(&payload[..n]);
    out
}

/// Strips the leading Report ID byte (`0x00` or `0x03`) from a reply frame.
fn strip_rid(frame: &[u8], expected_rid: u8) -> Option<&[u8]> {
    if frame.is_empty() {
        return None;
    }
    if frame[0] == expected_rid {
        Some(&frame[1..])
    } else if expected_rid == RID_DIRECT {
        Some(frame)
    } else {
        None
    }
}

/// Parses an OMNI receiver `col01` pair-list reply (`01 ...`) -> paired product IDs.
pub fn decode_omni_pairs(frame: &[u8]) -> Vec<u16> {
    if frame.first() != Some(&RID_OMNI_PAIRS) {
        return Vec::new();
    }
    let mut pids = Vec::new();
    let mut off = 5usize;
    while off + 3 < frame.len() {
        let pid = u16::from_le_bytes([frame[off], frame[off + 1]]);
        if pid == 0 {
            break;
        }
        pids.push(pid);
        off += 4;
    }
    pids
}

/// Filters OMNI pair-list PIDs to return ONLY the paired mouse PID (skipping ROG keyboards!).
pub fn pick_omni_mouse_pid(pair_pids: &[u16]) -> Option<u16> {
    pair_pids
        .iter()
        .copied()
        .find(|&pid| !is_known_omni_keyboard_pid(pid) && lookup_mouse_meta(pid).is_some())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryReply {
    Level {
        percent: u8,
        charging: bool,
        voltage_mv: Option<u16>,
        sleep_secs: Option<u16>,
        power_tail: Option<[u8; 3]>,
    },
    Asleep,
}

/// Parses an ASUS `12 07` battery reply (`body` starts at `0x12`, report ID already stripped).
pub fn parse_battery_body(body: &[u8], scale: BatteryScale) -> Option<BatteryReply> {
    if body.len() >= 2 && body[0] == 0xFF && body[1] == 0xAA {
        return Some(BatteryReply::Asleep);
    }
    if body.len() < 10 || body[0] != 0x12 || body[1] != 0x07 {
        return None;
    }
    let max_raw = match scale {
        BatteryScale::Percent => 100,
        BatteryScale::Steps25 => 4,
    };
    let raw = body[4];
    if raw > max_raw {
        return None;
    }
    let charging = body[9] != 0;
    if raw == 0 && !charging {
        return Some(BatteryReply::Asleep);
    }
    let percent = match scale {
        BatteryScale::Percent => raw,
        BatteryScale::Steps25 => raw.saturating_mul(25).min(100),
    };
    let raw_mv = u16::from_le_bytes([body[7], body[8]]);
    let voltage_mv = (2500..=5000).contains(&raw_mv).then_some(raw_mv);
    let sleep_secs = match body[5] {
        SLEEP_NEVER_CODE => None,
        idx if usize::from(idx) < SLEEP_MINUTES_TABLE.len() => {
            Some(SLEEP_MINUTES_TABLE[usize::from(idx)] * 60)
        }
        _ => None,
    };
    let power_tail = (body.len() >= 12 && body[10] <= 1 && body[11] <= 1)
        .then_some([body[6], body[10], body[11]]);
    Some(BatteryReply::Level {
        percent,
        charging,
        voltage_mv,
        sleep_secs,
        power_tail,
    })
}

fn transact_body(
    handle: &HidHandle,
    rid: u8,
    req_payload: &[u8],
    timeout_ms: u64,
    mut accept: impl FnMut(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    let tx = build_frame(rid, req_payload);
    handle.flush();
    handle.write_report(&tx, 300).ok()?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, timeout_ms as u128) as u32;
        let Ok(frame) = handle.read_report(rem) else {
            break;
        };
        let Some(body) = strip_rid(&frame, rid) else {
            continue;
        };
        if accept(body) {
            return Some(body.to_vec());
        }
    }
    None
}

fn query_battery_on_channel(
    coll: &HidCollection,
    rid: u8,
    scale: BatteryScale,
    wired: bool,
) -> Result<BatteryInfo, ProtocolError> {
    let handle = HidHandle::open_rw(coll)?;
    for _attempt in 0..2 {
        let tx = build_frame(rid, &[0x12, 0x07]);
        handle.flush();
        handle.write_report(&tx, 300)?;
        let deadline = Instant::now() + Duration::from_millis(450);
        while Instant::now() < deadline {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(1, 450) as u32;
            let Ok(frame) = handle.read_report(rem) else {
                break;
            };
            let Some(body) = strip_rid(&frame, rid) else {
                continue;
            };
            match parse_battery_body(body, scale) {
                Some(BatteryReply::Level {
                    percent,
                    charging,
                    voltage_mv,
                    ..
                }) => {
                    return Ok(BatteryInfo {
                        online: true,
                        percent: Some(percent),
                        voltage_percent: None,
                        charging: Some(charging || wired),
                        voltage_mv,
                        device_addr: None,
                        detected_model: None,
                        raw_battery: Some(RawFrame::from_slice(&frame)),
                        raw_online: None,
                    });
                }
                Some(BatteryReply::Asleep) => {
                    return Ok(BatteryInfo::offline(
                        None,
                        None,
                        Some(RawFrame::from_slice(&frame)),
                    ));
                }
                None => {}
            }
        }
    }
    Ok(BatteryInfo::offline(None, None, None))
}

fn read_driver_on_channel(
    coll: &HidCollection,
    rid: u8,
    effective_pid: u16,
) -> Result<DriverInfo, ProtocolError> {
    let mut info = DriverInfo::default();
    let Some(meta) = lookup_mouse_meta(effective_pid) else {
        return Ok(info);
    };
    info.detected_model = Some(meta.name);
    if !meta.verified_rw {
        return Ok(info);
    }

    let handle = HidHandle::open_rw(coll)?;

    // 1. Active DPI stage (`12 00`, byte 11 = 1..=4)
    if let Some(body) = transact_body(&handle, rid, &[0x12, 0x00], 350, |b| {
        b.len() >= 12 && b[0] == 0x12 && b[1] == 0x00
    }) {
        let stage = body[11];
        if (1..=4).contains(&stage) {
            info.active_dpi_stage = Some(stage);
        }
        if meta.has_power_config && body.len() >= 17 {
            let bcd_ok = |v: u8| (v >> 4) <= 9 && (v & 0x0F) <= 9;
            if bcd_ok(body[14])
                && bcd_ok(body[15])
                && bcd_ok(body[16])
                && (body[14] | body[15] | body[16]) != 0
            {
                info.mouse_firmware =
                    Some(format!("{:x}.{:02x}.{:02x}", body[16], body[15], body[14]));
            }
        }
    }

    // 2. Settings block (`12 04 00`, 4 stages => rate@12, debounce@14, angleSnap@16)
    if let Some(body) = transact_body(&handle, rid, &[0x12, 0x04, 0x00], 350, |b| {
        b.len() >= 17 && b[0] == 0x12 && b[1] == 0x04 && b[2] == 0x00
    }) {
        let rate_idx = usize::from(body[12] & 0x07);
        if let Some(&hz) = POLLING_RATES_ALL.get(rate_idx) {
            info.polling_rate_hz = Some(hz);
        }
        if meta.has_debounce {
            let db_raw = body[14];
            if (0x02..=0x07).contains(&db_raw) {
                info.debounce_ms = Some(db_raw * 4 + 4);
            }
        }
        info.angle_snapping = Some(body[16] == 0x01);
    }

    // 3. X/Y DPI stages (`12 04 02`, 4 × 4B LE `(raw + 1) * 50`)
    if let Some(body) = transact_body(&handle, rid, &[0x12, 0x04, 0x02], 350, |b| {
        b.len() >= 20 && b[0] == 0x12 && b[1] == 0x04 && b[2] == 0x02
    }) {
        let mut stages = Vec::with_capacity(4);
        for i in 0..4 {
            let raw = u16::from_le_bytes([body[4 + i * 4], body[5 + i * 4]]);
            stages.push((u32::from(raw) + 1) * 50);
        }
        if let Some(st) = info.active_dpi_stage
            && let Some(&dpi) = stages.get(usize::from(st - 1))
        {
            info.active_dpi = Some(dpi);
        }
        info.dpi_stages = Some(stages);
    }

    // 4. Stage indicator RGB colors (`12 04 03`, preserved on every DPI write!)
    if meta.has_dpi_colors
        && let Some(body) = transact_body(&handle, rid, &[0x12, 0x04, 0x03], 350, |b| {
            b.len() >= 16 && b[0] == 0x12 && b[1] == 0x04 && b[2] == 0x03
        })
    {
        let mut colors = [[0u8; 3]; 4];
        for (i, slot) in colors.iter_mut().enumerate() {
            *slot = [body[4 + i * 3], body[5 + i * 3], body[6 + i * 3]];
        }
        info.asus_dpi_colors = Some(colors);
    }

    // 5. Lift-off distance (`12 06`, byte 7: 0=Low/1.0mm, 1=High/2.0mm)
    if let Some(body) = transact_body(&handle, rid, &[0x12, 0x06], 350, |b| {
        b.len() >= 8 && b[0] == 0x12 && b[1] == 0x06
    }) {
        info.lod_mm = match body[7] {
            0 => Some(1.0),
            1 => Some(2.0),
            _ => None,
        };
    }

    // 6. Power config / Sleep (`12 07`, on `has_power_config` models like Harpe Ace Mini)
    if meta.has_power_config
        && let Some(body) = transact_body(&handle, rid, &[0x12, 0x07], 350, |b| {
            b.len() >= 12 && b[0] == 0x12 && b[1] == 0x07
        })
        && let Some(BatteryReply::Level {
            sleep_secs,
            power_tail,
            ..
        }) = parse_battery_body(&body, BatteryScale::Percent)
    {
        info.sleep_secs = sleep_secs;
        info.asus_power_tail = power_tail;
    }

    Ok(info)
}

fn read_omni_paired_mouse_pid(pairs_coll: &HidCollection) -> Option<u16> {
    let handle = HidHandle::open_rw(pairs_coll).ok()?;
    let tx = build_frame(RID_OMNI_PAIRS, &[0xA0, 0x00, 0x00]);
    handle.flush();
    handle.write_report(&tx, 300).ok()?;
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, 500) as u32;
        let Ok(frame) = handle.read_report(rem) else {
            break;
        };
        if frame.first() == Some(&RID_OMNI_PAIRS) {
            let pids = decode_omni_pairs(&frame);
            return pick_omni_mouse_pid(&pids);
        }
    }
    None
}

fn find_omni_mouse_col<'a>(
    pairs_coll: &HidCollection,
    all_colls: &'a [HidCollection],
) -> Option<&'a HidCollection> {
    let sibling = pairs_coll.physical_sibling_key();
    all_colls
        .iter()
        .find(|c| {
            c.vid == VID_ASUS_ROG
                && c.pid == PID_OMNI_RECEIVER
                && c.interface == Some(2)
                && path_has_col(c, 3)
                && c.physical_sibling_key() == sibling
        })
        .or_else(|| {
            all_colls.iter().find(|c| {
                c.vid == VID_ASUS_ROG
                    && c.pid == PID_OMNI_RECEIVER
                    && c.interface == Some(2)
                    && path_has_col(c, 3)
            })
        })
}

/// Polls an ASUS ROG endpoint (handling OMNI keyboard filtering & SpeedNova 8K seamlessly).
pub fn poll_endpoint_devices(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    fetch_driver: bool,
) -> Vec<PolledSlot> {
    if spec.pid == PID_OMNI_RECEIVER {
        let Some(mouse_pid) = read_omni_paired_mouse_pid(coll) else {
            // Receiver has only a keyboard or nothing paired — emit zero mouse slots!
            return Vec::new();
        };
        let Some(mouse_coll) = find_omni_mouse_col(coll, all_colls) else {
            return Vec::new();
        };
        let meta = lookup_mouse_meta(mouse_pid);
        let scale = meta.map_or(BatteryScale::Percent, |m| m.scale);
        let battery = query_battery_on_channel(mouse_coll, RID_OMNI_MOUSE, scale, false);
        let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
            let mut info =
                read_driver_on_channel(mouse_coll, RID_OMNI_MOUSE, mouse_pid).unwrap_or_default();
            info.asus_omni_mouse_pid = Some(mouse_pid);
            let caps = write_capabilities(spec, &info);
            Some((info, caps))
        } else {
            None
        };
        return vec![PolledSlot {
            device_index: 0xFF,
            canonical_key: Some(canonical_key_for_pid(mouse_pid)),
            dynamic_name: meta.map(|m| m.name.to_string()),
            battery,
            driver,
        }];
    }

    let rid = if spec.pid == PID_SPEEDNOVA_8K {
        RID_OMNI_MOUSE
    } else {
        RID_DIRECT
    };
    let meta = lookup_mouse_meta(spec.pid);
    let scale = meta.map_or(BatteryScale::Percent, |m| m.scale);
    let wired = spec.connection == ConnectionMode::Wired;
    let battery = query_battery_on_channel(coll, rid, scale, wired);
    let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
        let info = read_driver_on_channel(coll, rid, spec.pid).unwrap_or_default();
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

pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    let rid = if spec.pid == PID_SPEEDNOVA_8K {
        RID_OMNI_MOUSE
    } else {
        RID_DIRECT
    };
    let scale = lookup_mouse_meta(spec.pid).map_or(BatteryScale::Percent, |m| m.scale);
    query_battery_on_channel(coll, rid, scale, spec.connection == ConnectionMode::Wired)
}

pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    let rid = if spec.pid == PID_SPEEDNOVA_8K {
        RID_OMNI_MOUSE
    } else {
        RID_DIRECT
    };
    read_driver_on_channel(coll, rid, spec.pid)
}

fn effective_meta(spec: &DeviceSpec, info: &DriverInfo) -> Option<AsusModelMeta> {
    let pid = info.asus_omni_mouse_pid.unwrap_or(spec.pid);
    lookup_mouse_meta(pid)
}

/// Hardware-verified write capabilities (strictly read-only for SpeedNova 8K & legacy step models).
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    let Some(meta) = effective_meta(spec, info) else {
        return WriteCaps {
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    };
    if !meta.verified_rw {
        return WriteCaps {
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    WriteCaps {
        writable: true,
        can_edit_dpi: true,
        dpi_min: 50,
        dpi_max: meta.max_dpi,
        dpi_button_step: 50,
        dpi_fine_step: None,
        polling_rates: POLLING_RATES_VERIFIED_WRITABLE.to_vec(),
        lod_tenths_mm: vec![10, 20],
        sleep_secs: if meta.has_power_config {
            SLEEP_MINUTES_TABLE.iter().map(|&m| m * 60).collect()
        } else {
            Vec::new()
        },
        debounce_presets_ms: if meta.has_debounce {
            DEBOUNCE_MS_PRESETS.to_vec()
        } else {
            Vec::new()
        },
        debounce_max_ms: if meta.has_debounce { 32 } else { 0 },
        can_motion_sync: false,
        can_angle_snapping: true,
        can_ripple_control: false,
        sensor_modes: Vec::new(),
        sensor_mode_lock: None,
        can_turbo_20k: false,
        turbo_20k_lock: None,
        turbo_links_perf_mode: false,
        readonly_notice: None,
    }
}

/// Plans exact ASUS ROG write + `50 03` save frames for verified models.
pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    let Some(meta) = effective_meta(spec, info) else {
        return Err(ProtocolError::Unsupported("unrecognized ASUS ROG model"));
    };
    if !meta.verified_rw {
        return Err(ProtocolError::Unsupported(
            "this ASUS ROG model is read-only in this release",
        ));
    }
    let rid = if spec.pid == PID_OMNI_RECEIVER {
        RID_OMNI_MOUSE
    } else {
        RID_DIRECT
    };
    let save_frame = RawFrame::from_slice(&build_frame(rid, &[0x50, 0x03]));

    match param {
        WriteParam::ActiveDpiStage(stage) => {
            if !(1..=4).contains(&stage) {
                return Err(ProtocolError::InvalidParam(
                    "ASUS ROG DPI stage must be 1..=4",
                ));
            }
            let f = build_frame(rid, &[0x51, 0x31, 0x09, 0x00, stage]);
            Ok(PlannedWrite {
                summary: format!("{} active DPI stage -> {stage}", meta.name),
                frames: vec![RawFrame::from_slice(&f), save_frame],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            if !(1..=4).contains(&stage) {
                return Err(ProtocolError::InvalidParam(
                    "ASUS ROG DPI stage must be 1..=4",
                ));
            }
            let aligned = align_dpi(dpi).min(meta.max_dpi);
            let encoded = ((aligned / 50) - 1) as u16;
            let [lo, hi] = encoded.to_le_bytes();
            let mut payload = vec![0x51, 0x31, stage - 1, 0x00, lo, hi];
            if meta.has_dpi_colors {
                let rgb = info
                    .asus_dpi_colors
                    .and_then(|c| c.get(usize::from(stage - 1)).copied())
                    .unwrap_or([0xFF, 0x00, 0x00]);
                payload.extend_from_slice(&rgb);
            }
            let f = build_frame(rid, &payload);
            Ok(PlannedWrite {
                summary: format!("{} DPI stage {stage} -> {aligned}", meta.name),
                frames: vec![RawFrame::from_slice(&f), save_frame],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            let Some(idx) = POLLING_RATES_VERIFIED_WRITABLE
                .iter()
                .position(|&r| r == hz)
            else {
                return Err(ProtocolError::InvalidParam(
                    "ASUS ROG writable polling rates are 125/250/500/1000 Hz",
                ));
            };
            // 4 DPI stages => FIELD_RATE = 4 + 0 = 4
            let f = build_frame(rid, &[0x51, 0x31, 0x04, 0x00, idx as u8]);
            Ok(PlannedWrite {
                summary: format!("{} polling rate -> {hz} Hz", meta.name),
                frames: vec![RawFrame::from_slice(&f), save_frame],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DebounceMs(ms) => {
            if !meta.has_debounce || !DEBOUNCE_MS_PRESETS.contains(&ms) {
                return Err(ProtocolError::InvalidParam(
                    "ASUS ROG debounce must be 12/16/20/24/28/32 ms on supported models",
                ));
            }
            // FIELD_DEBOUNCE = 4 + 1 = 5; wire value = ms / 4 - 1
            let f = build_frame(rid, &[0x51, 0x31, 0x05, 0x00, ms / 4 - 1]);
            Ok(PlannedWrite {
                summary: format!("{} debounce -> {ms} ms", meta.name),
                frames: vec![RawFrame::from_slice(&f), save_frame],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::AngleSnapping(enabled) => {
            // FIELD_SNAPPING = 4 + 2 = 6
            let f = build_frame(rid, &[0x51, 0x31, 0x06, 0x00, u8::from(enabled)]);
            Ok(PlannedWrite {
                summary: format!(
                    "{} angle snapping -> {}",
                    meta.name,
                    if enabled { "ON" } else { "OFF" }
                ),
                frames: vec![RawFrame::from_slice(&f), save_frame],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            let raw = match tenths {
                10 => 0u8,
                20 => 1u8,
                _ => {
                    return Err(ProtocolError::InvalidParam(
                        "ASUS ROG LOD supports 1.0 mm (Low) or 2.0 mm (High)",
                    ));
                }
            };
            let f = build_frame(rid, &[0x51, 0x35, 0xFF, 0x00, 0xFF, raw]);
            Ok(PlannedWrite {
                summary: format!("{} LOD -> {}.0 mm", meta.name, tenths / 10),
                frames: vec![RawFrame::from_slice(&f), save_frame],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SleepSecs(secs) => {
            if !meta.has_power_config {
                return Err(ProtocolError::Unsupported(
                    "sleep configuration is unsupported on this ASUS ROG model",
                ));
            }
            let mins = secs / 60;
            let Some(code) = SLEEP_MINUTES_TABLE.iter().position(|&m| m == mins) else {
                return Err(ProtocolError::InvalidParam(
                    "ASUS ROG sleep must be 1/2/3/5/10 min",
                ));
            };
            let [warning, bat_type, full_fx] = info.asus_power_tail.unwrap_or([20, 1, 0]);
            let f = build_frame(
                rid,
                &[
                    0x51, 0x37, 0x00, 0x00, code as u8, 0x00, warning, bat_type, full_fx,
                ],
            );
            Ok(PlannedWrite {
                summary: format!("{} sleep -> {mins} min", meta.name),
                frames: vec![RawFrame::from_slice(&f), save_frame],
                needs_reconnect_delay: false,
            })
        }
        _ => Err(ProtocolError::Unsupported(
            "parameter not supported by ASUS ROG protocol",
        )),
    }
}

fn readback_matches(param: WriteParam, info: &DriverInfo, max_dpi: u32) -> bool {
    match param {
        WriteParam::ActiveDpiStage(st) => info.active_dpi_stage == Some(st),
        WriteParam::DpiStageValue { stage, dpi } => info
            .dpi_stages
            .as_ref()
            .and_then(|v| v.get(usize::from(stage - 1)).copied())
            .is_some_and(|v| v == align_dpi(dpi).min(max_dpi)),
        WriteParam::PollingRateHz(hz) => info.polling_rate_hz == Some(hz),
        WriteParam::DebounceMs(ms) => info.debounce_ms == Some(ms),
        WriteParam::AngleSnapping(on) => info.angle_snapping == Some(on),
        WriteParam::LodTenthsMm(t) => info.lod_mm.is_some_and(|m| (m * 10.0).round() as u8 == t),
        WriteParam::SleepSecs(s) => info.sleep_secs == Some(s),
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
    let planned = plan_write(spec, info, param)?;
    let meta = effective_meta(spec, info)
        .ok_or(ProtocolError::Unsupported("unrecognized ASUS ROG model"))?;
    let (io_coll, rid, effective_pid) = if spec.pid == PID_OMNI_RECEIVER {
        let mouse_coll =
            find_omni_mouse_col(coll, all_colls).ok_or(ProtocolError::WriteFailed {
                stage: "online",
                detail: "ROG OMNI mouse channel col03 not found",
            })?;
        (
            mouse_coll,
            RID_OMNI_MOUSE,
            info.asus_omni_mouse_pid.unwrap_or(spec.pid),
        )
    } else {
        (coll, RID_DIRECT, spec.pid)
    };

    let bat = query_battery_on_channel(
        io_coll,
        rid,
        meta.scale,
        spec.connection == ConnectionMode::Wired,
    )?;
    if !bat.online {
        return Err(ProtocolError::WriteFailed {
            stage: "online",
            detail: "ASUS ROG mouse is offline or asleep",
        });
    }

    let handle = HidHandle::open_rw(io_coll)?;
    let mut steps = Vec::with_capacity(planned.frames.len());
    for tx in &planned.frames {
        handle.flush();
        handle.write_report(tx.as_slice(), 400)?;
        let rx = handle.read_report(350).ok();
        let rx_frames = rx
            .map(|r| vec![(0u64, RawFrame::from_slice(&r))])
            .unwrap_or_default();
        steps.push(WriteTraceStep {
            tx: *tx,
            rx_frames,
            ack_matched: true,
            attempts: 1,
        });
        thread::sleep(Duration::from_millis(25));
    }
    drop(handle);

    let mut readback = read_driver_on_channel(io_coll, rid, effective_pid)?;
    readback.asus_omni_mouse_pid = info.asus_omni_mouse_pid;
    let matched = readback_matches(param, &readback, meta.max_dpi);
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
            detail: "ASUS ROG readback unavailable",
        });
    };
    if !trace.readback_matched {
        return Err(ProtocolError::WriteFailed {
            stage: "mismatch",
            detail: "ASUS ROG hardware readback mismatch",
        });
    }
    Ok(readback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Brand, ProtocolKind, SensorKind};

    #[test]
    fn omni_receiver_filters_keyboards_and_decodes_steps_vs_percent() {
        // Pair list containing ROG Azoth X keyboard (0x1C25) + ROG Harpe Ace Mini mouse (0x1B65)
        let mut pair_frame = [0u8; 20];
        pair_frame[0] = RID_OMNI_PAIRS;
        pair_frame[5..7].copy_from_slice(&0x1C25u16.to_le_bytes()); // keyboard
        pair_frame[9..11].copy_from_slice(&0x1B65u16.to_le_bytes()); // mouse
        let pids = decode_omni_pairs(&pair_frame);
        assert_eq!(pids, vec![0x1C25, 0x1B65]);
        assert_eq!(pick_omni_mouse_pid(&pids), Some(0x1B65));

        // Keyboard-only OMNI receiver yields None (never misreports keyboard as mouse!)
        assert_eq!(pick_omni_mouse_pid(&[0x1A85, 0x1C25]), None);

        // Battery: legacy 25% steps vs modern 1% fine + sleep guard
        let mut body = [0u8; 12];
        body[0..2].copy_from_slice(&[0x12, 0x07]);
        body[4] = 3;
        body[9] = 0;
        assert!(matches!(
            parse_battery_body(&body, BatteryScale::Steps25),
            Some(BatteryReply::Level {
                percent: 75,
                charging: false,
                ..
            })
        ));
        body[4] = 87;
        body[9] = 1;
        assert!(matches!(
            parse_battery_body(&body, BatteryScale::Percent),
            Some(BatteryReply::Level {
                percent: 87,
                charging: true,
                ..
            })
        ));
        body[4] = 0;
        body[9] = 0;
        assert_eq!(
            parse_battery_body(&body, BatteryScale::Percent),
            Some(BatteryReply::Asleep)
        );
        assert_eq!(
            parse_battery_body(&[0xFF, 0xAA, 0x00], BatteryScale::Percent),
            Some(BatteryReply::Asleep)
        );

        // SpeedNova 8K (`1AD0`) stays strictly read-only
        let sn_spec = DeviceSpec {
            vid: VID_ASUS_ROG,
            pid: PID_SPEEDNOVA_8K,
            default_name: "ROG Harpe II Ace",
            brand: Brand::AsusRog,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::AsusRog,
            default_sensor: SensorKind::Native,
        };
        let caps = write_capabilities(&sn_spec, &DriverInfo::default());
        assert!(!caps.writable);
        assert_eq!(caps.readonly_notice, Some(ReadOnlyNotice::ReadOnlySubmodel));

        // Harpe Ace Mini (`1B63`) preserves stage RGB on DPI write and caps polling at <=1000 Hz
        let mini_spec = DeviceSpec {
            pid: 0x1B63,
            default_name: "ROG Harpe Ace Mini",
            connection: ConnectionMode::Wired,
            ..sn_spec
        };
        let info = DriverInfo {
            asus_dpi_colors: Some([[0x11, 0x22, 0x33], [0, 0, 0], [0, 0, 0], [0, 0, 0]]),
            ..DriverInfo::default()
        };
        let plan = plan_write(
            &mini_spec,
            &info,
            WriteParam::DpiStageValue {
                stage: 1,
                dpi: 1600,
            },
        )
        .expect("Harpe Ace Mini DPI plan");
        assert_eq!(plan.frames.len(), 2);
        // 1600 / 50 - 1 = 31 = 0x001F, followed by preserved RGB [0x11, 0x22, 0x33]
        assert_eq!(
            &plan.frames[0].as_slice()[..10],
            &[0x00, 0x51, 0x31, 0x00, 0x00, 0x1F, 0x00, 0x11, 0x22, 0x33]
        );
        assert_eq!(&plan.frames[1].as_slice()[..3], &[0x00, 0x50, 0x03]);
        assert!(plan_write(&mini_spec, &info, WriteParam::PollingRateHz(8000)).is_err());
    }
}
