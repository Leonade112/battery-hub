//! CompX / Nordic 52833/52840 17-byte Report 0x08 protocol (`FF02:0002`).
//!
//! Shared by:
//! - Pulsar Bibimbap (`cMouse`, VID `0x3710`): TenZ 2.0 (XS-2/3955), X2H CrazyLight (XS-1/x1), etc.
//! - ATK F1 V2 (`VID 0x373B`): F1 Ultimate 2.0 / Extreme 2.0 / Ultra Max 2.0 / Leviatan 2.0 / 2.0+
//! - Scyrox CompX revision (`VID 0x3554`): V8s (`F517`/`F515`, 3955) & V8/V6 (`F5F7`/`F5F6`, 3950)
//!
//! Frame layout (17 bytes, Report ID `0x08` included):
//!   `[0]`      = `0x08` (Report ID)
//!   `[1]`      = Command (`0x01` handshake, `0x03` online, `0x04` battery, `0x07` write flash,
//!                `0x08` read flash, `0x0E` active profile, `0x10` ReadCIDMID, `0x12` mouse FW,
//!                `0x1D` dongle FW)
//!   `[2]`      = Status (`0x00` = OK on replies)
//!   `[3..5]`   = Flash address big-endian (`cmd 0x07` / `0x08`)
//!   `[5]`      = Data length (`0..=10`)
//!   `[6..16]`  = Payload (10 bytes)
//!   `[16]`     = Checksum = `(0x55 - sum(bytes[0..16])) & 0xFF`

use std::thread;
use std::time::{Duration, Instant};

use crate::hid::{HidCollection, HidHandle, enumerate_hid};
use crate::protocol::{
    BatteryInfo, DriverInfo, PerfLockReason, PerfRawDiag, PlannedWrite, ProtocolError, RawFrame,
    SensorMode, WriteCaps, WriteParam, WriteTraceReport, WriteTraceStep, collection_matches,
};
use crate::registry::{Brand, ConnectionMode, DeviceSpec, SensorKind, refine_compx_identity};

const REPORT_ID: u8 = 0x08;
const FRAME_LEN: usize = 17;
const CHECKSUM_TARGET: u8 = 0x55;
const REPLY_TIMEOUT_MS: u64 = 450;

const CMD_HANDSHAKE: u8 = 0x01;
const CMD_ONLINE: u8 = 0x03;
const CMD_BATTERY: u8 = 0x04;
const CMD_WRITE_FLASH: u8 = 0x07;
const CMD_READ_FLASH: u8 = 0x08;
const CMD_ACTIVE_PROFILE: u8 = 0x0E;
const CMD_READ_CID_MID: u8 = 0x10;
const CMD_MOUSE_FW: u8 = 0x12;
const CMD_DONGLE_FW: u8 = 0x1D;

const FLASH_SYSTEM: u16 = 0x0000; // 6B: polling rate, dpi count, active dpi stage
const FLASH_REPORT_RATE: u16 = 0x0000; // 2B sealed
const FLASH_CURRENT_DPI: u16 = 0x0004; // 2B sealed (0-based active DPI stage index)
const FLASH_SCYROX_20K: u16 = 0x0008; // 2B sealed: Scyrox CompX 3955 (V8s) 20K FPS toggle
const FLASH_LOD: u16 = 0x000A; // 2B sealed: lift-off distance code + seal
const FLASH_DPI_LEGACY: u16 = 0x000C; // 4B per stage
const FLASH_DPI_3955: u16 = 0x1B00; // 6B per stage (XS-2 / PAW3955 / PAW3955Master)
const FLASH_ADVANCED: u16 = 0x00A9; // 10B: debounce, motion_sync, sleep(0xAD), angle_snap, ripple
const FLASH_DEBOUNCE: u16 = 0x00A9; // 2B sealed (ms)
const FLASH_MOTION_SYNC: u16 = 0x00AB; // 2B sealed (0/1)
const FLASH_SLEEP: u16 = 0x00AD; // 2B sealed (10s units)
const FLASH_ANGLE_SNAP: u16 = 0x00AF; // 2B sealed (0/1)
const FLASH_RIPPLE: u16 = 0x00B1; // 2B sealed (0/1)
const FLASH_PERF_STATE: u16 = 0x00B5; // 2B sealed (Pulsar 20K Turbo / Scyrox Competitive) or 6B row (ATK)
const FLASH_SLEEP_ALT: u16 = 0x00B7; // 2B sealed: Pulsar Performance/Sleep mirror (10s units)
const FLASH_SENSOR_MODE: u16 = 0x00B9; // 2B sealed: Pulsar SensorMode (0=LP, 1=HP; wired/>1kHz auto-Corded)

/// Verified ATK CompX `0x00B5` row marker at bytes `[2..4]` (`0x06 + 0x4F == 0x55`).
const ATK_PERF_MARKER: [u8; 2] = [0x06, 0x4F];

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

/// Decodes a CompX polling rate code byte into Hz, accounting for early LAMZU wired/1K models
/// (`3554:F50D/F50F`) where `0x10` encodes `1000 Hz` rather than `2000 Hz`.
pub fn decode_polling_rate_for_spec(spec: &DeviceSpec, code: u8) -> Option<u16> {
    if spec.brand == Brand::Lamzu && matches!(spec.pid, 0xF50D | 0xF50F) && code == 0x10 {
        return Some(1000);
    }
    decode_polling_rate(code)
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

/// Encodes a CompX polling rate in Hz into its flash code byte.
/// Verified against `bbb.pulsar.gg/cMouse/js/app.3c0ec370.js` (`_i`) and OpenMouse `pulsarEncodePollingRate`.
pub fn encode_polling_rate(hz: u16) -> Option<u8> {
    match hz {
        125 => Some(0x08),
        250 => Some(0x04),
        500 => Some(0x02),
        1000 => Some(0x01),
        2000 => Some(0x10),
        4000 => Some(0x20),
        8000 => Some(0x40),
        _ => None,
    }
}

/// Decodes CompX `cmd 0x01` handshake `info.type` (`frame[12]`) into hardware max polling rate (Hz).
/// Verified against `bbb.pulsar.gg/cMouse/js/app.3c0ec370.js`:
/// `0=wireless 1K, 1=wireless 4K, 2=wired 1K, 3=wired 8K, 4=wireless 2K, 5=wireless 8K`.
pub const fn decode_max_polling_rate(conn_type: u8) -> Option<u16> {
    match conn_type {
        0 | 2 => Some(1000),
        4 => Some(2000),
        1 => Some(4000),
        3 | 5 => Some(8000),
        _ => None,
    }
}

/// Packs a single-byte CompX sealed register pair `[val, (0x55 - val) & 0xFF]`.
#[inline]
pub const fn pack_sealed_byte(val: u8) -> [u8; 2] {
    [val, CHECKSUM_TARGET.wrapping_sub(val)]
}

/// Builds a 17-byte `cmd 0x07` flash write frame for a 2-byte sealed register.
pub fn build_write_sealed_byte(addr: u16, val: u8) -> [u8; FRAME_LEN] {
    let pair = pack_sealed_byte(val);
    build_frame(CMD_WRITE_FLASH, addr, 2, &pair)
}

/// Validates a `(value, seal)` pair where `(value + seal) & 0xFF == 0x55`.
fn unpack_sealed_byte(pair: &[u8]) -> Option<u8> {
    if pair.len() < 2 {
        return None;
    }
    (pair[0].wrapping_add(pair[1]) == CHECKSUM_TARGET).then_some(pair[0])
}

/// Returns `(min_dpi, max_dpi, ui_coarse_button_step)` based on actual hardware register resolution
/// (NOT artificially crippled by vendor web-UI sliders).
pub const fn dpi_limits(sensor: SensorKind) -> (u32, u32, u32) {
    match sensor {
        // 6-byte `0x1B00` LE (`DPI - 1`) hardware registers: native 1-DPI resolution!
        SensorKind::Pulsar3955 => (50, 42_000, 10),
        SensorKind::Scyrox3955 => (50, 50_000, 10), // 1 DPI (50..=42000), 2 DPI (42002..=50000)
        SensorKind::AtkPaw3955Master => (50, 40_000, 10),
        // 4-byte `0x000C` multi-band hardware registers: 10 (<=10k), 50 (<=30k), 100 (>30k)
        SensorKind::PulsarX1 => (10, 32_000, 10),
        SensorKind::AtkUltra => (10, 42_000, 10),
        // 4-byte `0x000C` physical 50-DPI registers
        SensorKind::Pulsar3950 => (50, 32_000, 50), // 50 (<=30k), 100 (>30k)
        SensorKind::Scyrox3950 => (50, 30_000, 50),
        SensorKind::Lamzu3395 | SensorKind::Vgn3395 => (50, 26_000, 50),
        SensorKind::AtkStep50 => (100, 30_000, 50),
        SensorKind::Wlmouse26k
        | SensorKind::Wlmouse30k
        | SensorKind::Wlmouse50k
        | SensorKind::Native => (50, 32_000, 50),
    }
}

/// Clamps `dpi` to the sensor's legal range and rounds to the nearest hardware-representable step.
pub fn align_dpi(sensor: SensorKind, dpi: u32) -> u32 {
    let (min_dpi, max_dpi, _) = dpi_limits(sensor);
    let clamped = dpi.clamp(min_dpi, max_dpi);
    match sensor {
        // 6-byte `0x1B00` LE `DPI - 1` registers: true 1-DPI hardware resolution.
        SensorKind::Pulsar3955 | SensorKind::AtkPaw3955Master => clamped,
        // Scyrox 3955 (`0x1B00` 6B): 1-DPI native in 50..=42000, 2× multiplier (step 2) in 42002..=50000.
        SensorKind::Scyrox3955 => {
            if clamped <= 42_000 {
                clamped
            } else {
                ((clamped + 1) & !1).clamp(42_002, max_dpi)
            }
        }
        SensorKind::PulsarX1 | SensorKind::AtkUltra => {
            if clamped <= 10_000 {
                ((clamped + 5) / 10 * 10).clamp(min_dpi, 10_000)
            } else if clamped <= 30_000 {
                let offset = clamped - 10_050;
                if clamped < 10_025 {
                    10_000
                } else {
                    (10_050 + ((offset + 25) / 50) * 50).min(30_000)
                }
            } else {
                let offset = clamped.saturating_sub(30_100);
                if clamped < 30_050 {
                    30_000
                } else {
                    (30_100 + ((offset + 50) / 100) * 100).min(max_dpi)
                }
            }
        }
        SensorKind::Pulsar3950 => {
            if clamped <= 30_000 {
                ((clamped + 25) / 50 * 50).clamp(min_dpi, 30_000)
            } else if clamped < 30_050 {
                30_000
            } else {
                (30_100 + (((clamped - 30_100) + 50) / 100) * 100).min(max_dpi)
            }
        }
        SensorKind::Scyrox3950
        | SensorKind::Lamzu3395
        | SensorKind::Vgn3395
        | SensorKind::AtkStep50 => ((clamped + 25) / 50 * 50).clamp(min_dpi, max_dpi),
        SensorKind::Wlmouse26k
        | SensorKind::Wlmouse30k
        | SensorKind::Wlmouse50k
        | SensorKind::Native => clamped,
    }
}

/// Returns the optional fine DPI step size for sensors whose hardware register natively supports
/// 1-DPI granularity (`0x1B00` 6-byte LE `DPI - 1`); returns `None` for 10-step / 50-step registers.
pub const fn dpi_fine_step(sensor: SensorKind) -> Option<u32> {
    match sensor {
        SensorKind::Pulsar3955 | SensorKind::Scyrox3955 | SensorKind::AtkPaw3955Master => Some(1),
        _ => None,
    }
}

/// Computes the next legal DPI when pressing the Flyout `-` (`dir < 0`) or `+` (`dir > 0`) button.
pub fn step_dpi(sensor: SensorKind, current: u32, dir: i32) -> u32 {
    let (min_dpi, max_dpi, base_step) = dpi_limits(sensor);
    let cur = align_dpi(sensor, current);
    if dir == 0 {
        return cur;
    }
    let step = match sensor {
        SensorKind::PulsarX1 | SensorKind::AtkUltra => {
            if dir > 0 {
                if cur < 10_000 {
                    10
                } else if cur < 30_000 {
                    50
                } else {
                    100
                }
            } else if cur <= 10_000 {
                10
            } else if cur <= 30_000 {
                50
            } else {
                100
            }
        }
        SensorKind::Pulsar3950 => {
            if (dir > 0 && cur >= 30_000) || (dir < 0 && cur > 30_000) {
                100
            } else {
                50
            }
        }
        _ => base_step,
    };
    let next = if dir > 0 {
        cur.saturating_add(step).min(max_dpi)
    } else {
        cur.saturating_sub(step).max(min_dpi)
    };
    align_dpi(sensor, next)
}

/// Steps `current` DPI by signed `delta` (e.g. `-10`, `-1`, `+1`, `+10`, `-50`, `+50`),
/// strictly clamped to the sensor's legal `[min_dpi, max_dpi]` range and aligned to hardware.
pub fn step_dpi_by(sensor: SensorKind, current: u32, delta: i32) -> u32 {
    if delta == 0 {
        return align_dpi(sensor, current);
    }
    if dpi_fine_step(sensor) == Some(1) {
        let (min_dpi, max_dpi, _) = dpi_limits(sensor);
        let cur = align_dpi(sensor, current);
        let mut mag = delta.unsigned_abs();
        // Scyrox 3955 uses a 2× hardware multiplier above 42,000 DPI (hardware step = 2).
        if sensor == SensorKind::Scyrox3955
            && mag == 1
            && ((delta > 0 && cur >= 42_000) || (delta < 0 && cur > 42_000))
        {
            mag = 2;
        }
        let next = if delta > 0 {
            cur.saturating_add(mag).min(max_dpi)
        } else {
            cur.saturating_sub(mag).max(min_dpi)
        };
        align_dpi(sensor, next)
    } else {
        step_dpi(sensor, current, delta.signum())
    }
}

/// Encodes one DPI stage payload (4 bytes for legacy `0x000C`, 6 bytes for `0x1B00` 3955).
/// Verified byte-for-byte against `bbb.pulsar.gg/cMouse/js/app.3c0ec370.js` (`Ti`/`Mi`) & OpenMouse.
pub fn encode_dpi_stage(sensor: SensorKind, dpi: u32) -> Option<Vec<u8>> {
    let aligned = align_dpi(sensor, dpi);
    match sensor {
        SensorKind::Pulsar3955 | SensorKind::Scyrox3955 | SensorKind::AtkPaw3955Master => {
            let (raw, flags) = if aligned <= 42_000 {
                (aligned - 1, 0x00u8)
            } else if sensor == SensorKind::Scyrox3955 && aligned <= 50_000 {
                (aligned / 2 - 1, 0x11u8)
            } else {
                return None;
            };
            let lo = (raw & 0xFF) as u8;
            let hi = ((raw >> 8) & 0xFF) as u8;
            let ext = ((raw >> 16) & 0x03) as u8;
            let f = (ext << 2) | (ext << 6) | flags;
            let sum = lo
                .wrapping_add(hi)
                .wrapping_add(lo)
                .wrapping_add(hi)
                .wrapping_add(f);
            let seal = CHECKSUM_TARGET.wrapping_sub(sum);
            Some(vec![lo, hi, lo, hi, f, seal])
        }
        SensorKind::PulsarX1 | SensorKind::AtkUltra => {
            let (raw, dpi_ex) = if aligned <= 10_000 {
                (aligned / 10 - 1, 0x00u8)
            } else if aligned <= 30_000 {
                ((aligned - 10_050) / 50, 0x22u8)
            } else {
                ((aligned / 2 - 10_050) / 50, 0x33u8)
            };
            let low = (raw & 0xFF) as u8;
            let high = ((raw >> 8) & 0x03) as u8;
            let flags = (high << 2) | (high << 6) | dpi_ex;
            let seal = CHECKSUM_TARGET
                .wrapping_sub(low)
                .wrapping_sub(low)
                .wrapping_sub(flags);
            Some(vec![low, low, flags, seal])
        }
        SensorKind::Pulsar3950
        | SensorKind::Scyrox3950
        | SensorKind::Lamzu3395
        | SensorKind::Vgn3395
        | SensorKind::AtkStep50 => {
            let (raw, dpi_ex) = if aligned <= 30_000 {
                (aligned / 50 - 1, 0x00u8)
            } else if sensor == SensorKind::Pulsar3950 {
                (aligned / 100 - 1, 0x11u8)
            } else {
                return None;
            };
            let low = (raw & 0xFF) as u8;
            let high = ((raw >> 8) & 0x03) as u8;
            let flags = (high << 2) | (high << 6) | dpi_ex;
            let seal = CHECKSUM_TARGET
                .wrapping_sub(low)
                .wrapping_sub(low)
                .wrapping_sub(flags);
            Some(vec![low, low, flags, seal])
        }
        SensorKind::Wlmouse26k
        | SensorKind::Wlmouse30k
        | SensorKind::Wlmouse50k
        | SensorKind::Native => None,
    }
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
        // 4-byte 50-DPI step records at flash 0x000C (PAW3395 / PAW3950 / Scyrox V8/V6 / LAMZU 3554)
        SensorKind::Pulsar3950
        | SensorKind::Scyrox3950
        | SensorKind::Lamzu3395
        | SensorKind::Vgn3395
        | SensorKind::AtkStep50 => {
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
        SensorKind::Wlmouse26k
        | SensorKind::Wlmouse30k
        | SensorKind::Wlmouse50k
        | SensorKind::Native => None,
    }
}

/// Decodes lift-off distance (LOD) code byte into millimetres for the given sensor.
pub fn decode_lod_mm(sensor: SensorKind, code: u8) -> Option<f32> {
    match sensor {
        SensorKind::PulsarX1
        | SensorKind::Pulsar3950
        | SensorKind::Scyrox3950
        | SensorKind::Vgn3395 => match code {
            0x03 => Some(0.7),
            0x01 => Some(1.0),
            0x02 => Some(2.0),
            _ => None,
        },
        SensorKind::Lamzu3395 => match code {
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
        SensorKind::Wlmouse26k
        | SensorKind::Wlmouse30k
        | SensorKind::Wlmouse50k
        | SensorKind::Native => None,
    }
}

/// Encodes lift-off distance in tenths of mm (e.g. `7` = `0.7 mm`) into sensor register code.
pub fn encode_lod_tenths(sensor: SensorKind, tenths_mm: u8) -> Option<u8> {
    match sensor {
        SensorKind::PulsarX1
        | SensorKind::Pulsar3950
        | SensorKind::Scyrox3950
        | SensorKind::Vgn3395 => match tenths_mm {
            7 => Some(0x03),
            10 => Some(0x01),
            20 => Some(0x02),
            _ => None,
        },
        SensorKind::Lamzu3395 => match tenths_mm {
            10 => Some(0x01),
            20 => Some(0x02),
            _ => None,
        },
        SensorKind::Pulsar3955
        | SensorKind::AtkUltra
        | SensorKind::AtkPaw3955Master
        | SensorKind::AtkStep50 => (7..=17).contains(&tenths_mm).then(|| tenths_mm - 6),
        SensorKind::Scyrox3955 => match tenths_mm {
            7 => Some(1),
            9 => Some(2),
            12 => Some(3),
            14 => Some(4),
            16 => Some(5),
            _ => None,
        },
        SensorKind::Wlmouse26k
        | SensorKind::Wlmouse30k
        | SensorKind::Wlmouse50k
        | SensorKind::Native => None,
    }
}

/// Returns the list of legal LOD stops (in tenths of mm) for `sensor`.
pub fn supported_lod_tenths(sensor: SensorKind) -> Vec<u8> {
    match sensor {
        SensorKind::Pulsar3955
        | SensorKind::AtkUltra
        | SensorKind::AtkPaw3955Master
        | SensorKind::AtkStep50 => (7..=17).collect(),
        SensorKind::PulsarX1
        | SensorKind::Pulsar3950
        | SensorKind::Scyrox3950
        | SensorKind::Vgn3395 => vec![7, 10, 20],
        SensorKind::Lamzu3395 => vec![10, 20],
        SensorKind::Scyrox3955 => vec![7, 9, 12, 14, 16],
        SensorKind::Wlmouse26k
        | SensorKind::Wlmouse30k
        | SensorKind::Wlmouse50k
        | SensorKind::Native => Vec::new(),
    }
}

/// Returns the verified auto-sleep presets (seconds) for `brand`.
pub fn supported_sleep_secs(brand: Brand) -> Vec<u16> {
    match brand {
        // Official Pulsar Bibimbap (`LightOffTimeOptions` without 2m), Scyrox CompX & LAMZU CompX
        Brand::Pulsar | Brand::Scyrox | Brand::Lamzu => vec![10, 30, 60, 300, 600, 1800],
        // Official OpenMouse ATK CompX (`SLEEP_SECONDS`)
        Brand::Atk
        | Brand::Wlmouse
        | Brand::Zowie
        | Brand::Mchose
        | Brand::Razer
        | Brand::Logitech
        | Brand::Vgn
        | Brand::Finalmouse
        | Brand::Rapoo
        | Brand::AsusRog
        | Brand::EndgameGear
        | Brand::Vaxee
        | Brand::Ninjutso => vec![30, 60, 120, 300, 600, 1800],
    }
}

/// Returns whether a sleep timeout (seconds) is legally accepted by `brand`.
fn is_valid_sleep_secs(brand: Brand, secs: u16) -> bool {
    if secs < 10 || !secs.is_multiple_of(10) || secs > 1800 {
        return false;
    }
    match brand {
        Brand::Pulsar | Brand::Scyrox | Brand::Lamzu => {
            matches!(secs, 10 | 30 | 60 | 120 | 300 | 600 | 1800)
        }
        Brand::Atk
        | Brand::Wlmouse
        | Brand::Zowie
        | Brand::Mchose
        | Brand::Razer
        | Brand::Logitech
        | Brand::Vgn
        | Brand::Finalmouse
        | Brand::Rapoo
        | Brand::AsusRog
        | Brand::EndgameGear
        | Brand::Vaxee
        | Brand::Ninjutso => matches!(secs, 30 | 60 | 120 | 300 | 600 | 1800),
    }
}

/// Returns `(presets_ms, max_ms)` for debounce time.
pub fn debounce_limits(brand: Brand, sensor: SensorKind) -> (Vec<u8>, u8) {
    if brand == Brand::Scyrox && sensor == SensorKind::Scyrox3950 {
        (vec![0, 2, 4, 6, 8, 12, 15, 30], 30)
    } else {
        (vec![0, 2, 4, 6, 8, 12, 15], 15)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AtkPerfWriteTier {
    /// Verified 3-tier `0x00B5` 6B row (`0=Basic, 1=Shard, 2=Shard MAX 20K`) — ATK F1 Ultimate 2.0 `(1, 8)`.
    ThreeTier,
    /// Verified 2-tier `0x00B5` 6B row (`0=Basic, 1=Competitive`) — ATK A9 Plus NK `(2, 83)` / R1 Pro Max `(2, 27)`.
    TwoTier,
    /// Unverified ATK CompX sub-model: safe read-only probe only.
    ReadOnly,
}

fn atk_perf_write_tier(cid_mid: Option<(u8, u8)>, marker_ok: bool) -> AtkPerfWriteTier {
    match cid_mid {
        Some((1, 8)) if marker_ok => AtkPerfWriteTier::ThreeTier,
        Some((2, 83)) | Some((2, 27)) => AtkPerfWriteTier::TwoTier,
        _ => AtkPerfWriteTier::ReadOnly,
    }
}

/// Decodes an ATK CompX 6-byte `0x00B5` sensor-performance row into `(SensorMode, marker_ok)`.
/// Verified against OpenMouse `atkDecodeSensorMode` (ATK F1 Ultimate 2.0 live capture) and `readPerformanceMode`.
pub fn decode_atk_perf_row(row: &[u8]) -> Option<(SensorMode, bool)> {
    if row.len() < 6 {
        return None;
    }
    let marker_ok = row[2] == ATK_PERF_MARKER[0] && row[3] == ATK_PERF_MARKER[1];
    let val = unpack_sealed_byte(&row[4..6])?;
    let mode = match val {
        0 => SensorMode::Standard,
        1 => SensorMode::Competitive,
        2 if marker_ok => SensorMode::Extreme,
        _ => return None,
    };
    Some((mode, marker_ok))
}

/// Encodes an ATK CompX 6-byte `0x00B5` sensor-performance row.
/// - For `F1 Ultimate 2.0 (1, 8)`: matches ATK HUB capture `[0x00, 0x55, 0x06, 0x4F, mode, 0x55 - mode]`.
/// - For 2-tier models `(2, 83)` / `(2, 27)`: preserves `existing_row[0..4]` when supplied.
pub fn encode_atk_perf_row(
    mode: SensorMode,
    existing_row: Option<&[u8]>,
    three_tier: bool,
) -> Option<[u8; 6]> {
    let code = match (mode, three_tier) {
        (SensorMode::Standard, _) => 0u8,
        (SensorMode::Competitive, _) => 1u8,
        (SensorMode::Extreme, true) => 2u8,
        _ => return None,
    };
    let pair = pack_sealed_byte(code);
    if three_tier {
        Some([
            0x00,
            CHECKSUM_TARGET,
            ATK_PERF_MARKER[0],
            ATK_PERF_MARKER[1],
            pair[0],
            pair[1],
        ])
    } else {
        let mut out = [
            0x00,
            CHECKSUM_TARGET,
            ATK_PERF_MARKER[0],
            ATK_PERF_MARKER[1],
            pair[0],
            pair[1],
        ];
        if let Some(prev) = existing_row
            && prev.len() >= 4
        {
            out[..4].copy_from_slice(&prev[..4]);
        }
        Some(out)
    }
}

/// Computes the exact hardware lock reason when Pulsar automatically forces `Corded` (full-speed)
/// sensor run mode: wired USB, wireless polling rate > 1000 Hz, or 20,000 FPS Turbo Mode enabled.
pub fn pulsar_corded_lock_reason(spec: &DeviceSpec, info: &DriverInfo) -> Option<PerfLockReason> {
    if spec.brand != Brand::Pulsar {
        return None;
    }
    let wired = spec.connection == ConnectionMode::Wired;
    let high_poll = info.polling_rate_hz.is_some_and(|hz| hz > 1000);
    let turbo_20k = info.turbo_20k == Some(true);
    if wired || high_poll || turbo_20k {
        Some(PerfLockReason::AutoCorded {
            wired,
            high_poll,
            turbo_20k,
        })
    } else {
        None
    }
}

/// Returns `true` when Pulsar hardware automatically forces `Corded` (full-speed) sensor mode
/// (wired USB, wireless polling rate > 1000 Hz, or 20,000 FPS Turbo Mode enabled).
pub fn is_pulsar_corded_locked(spec: &DeviceSpec, info: &DriverInfo) -> bool {
    pulsar_corded_lock_reason(spec, info).is_some()
}

/// Resolves effective Pulsar sensor mode from flash `0x00B9` (`0=LP, 1=HP`), overriding to
/// `SensorMode::Corded` whenever wired, >1000 Hz, or 20K Turbo Mode is active.
pub fn resolve_pulsar_sensor_mode(
    spec: &DeviceSpec,
    info: &DriverInfo,
    raw_b9: u8,
) -> Option<SensorMode> {
    if raw_b9 > 1 {
        return None;
    }
    Some(if is_pulsar_corded_locked(spec, info) {
        SensorMode::Corded
    } else if raw_b9 == 1 {
        SensorMode::HighSpeed
    } else {
        SensorMode::LowPower
    })
}

/// Computes hardware-verified writable capabilities for a CompX17 device.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    let sensor = info.sensor_kind.unwrap_or(spec.default_sensor);
    let (dpi_min, dpi_max, dpi_button_step) = dpi_limits(sensor);

    // VGN 391D dongles and unknown VGN submodels stay read-only until individually verified.
    if spec.brand == Brand::Vgn && spec.vid == crate::registry::VID_VGN_391D {
        return WriteCaps {
            readonly_notice: Some(crate::protocol::ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        };
    }
    let fallback_cap = if spec.brand == Brand::Lamzu {
        match spec.pid {
            0xF50D | 0xF50F => 1000, // Early LAMZU 1K receiver / wired ceiling
            0xF510 => 4000,          // Early LAMZU 4K receiver ceiling
            _ => 1000,
        }
    } else if spec.brand == Brand::Vgn {
        match spec.pid {
            0xF503 | 0xF58E | 0x1085 | 0xFB50 | 0x104D => 1000,
            0xF505 => 4000,
            _ => match spec.connection {
                ConnectionMode::Wired => 1000,
                ConnectionMode::Wireless => 8000,
            },
        }
    } else {
        match spec.connection {
            ConnectionMode::Wired => 1000,
            ConnectionMode::Wireless => 8000,
        }
    };
    let rate_cap = if (spec.brand == Brand::Lamzu && matches!(spec.pid, 0xF50D | 0xF50F))
        || (spec.brand == Brand::Vgn
            && matches!(spec.pid, 0xF503 | 0xF58E | 0x1085 | 0xFB50 | 0x104D))
    {
        // Strictly enforce 1000 Hz ceiling on 1K receivers even if handshake reports higher.
        1000
    } else {
        info.max_polling_rate_hz
            .unwrap_or(fallback_cap)
            .max(info.polling_rate_hz.unwrap_or(0))
    };
    let polling_rates: Vec<u16> = [125u16, 250, 500, 1000, 2000, 4000, 8000]
        .into_iter()
        .filter(|&hz| hz <= rate_cap)
        .collect();

    let (debounce_presets_ms, debounce_max_ms) = debounce_limits(spec.brand, sensor);

    // ATK A9 Ultimate `(1, 3)` stores AngleSnapping at `0x00BF` instead of `0x00AF`; keep it read-only.
    let angle_register_verified = match spec.brand {
        Brand::Pulsar | Brand::Scyrox | Brand::Lamzu | Brand::Vgn => true,
        Brand::Atk => info.cid_mid != Some((1, 3)),
        Brand::Wlmouse
        | Brand::Zowie
        | Brand::Mchose
        | Brand::Razer
        | Brand::Logitech
        | Brand::Finalmouse
        | Brand::Rapoo
        | Brand::AsusRog
        | Brand::EndgameGear
        | Brand::Vaxee
        | Brand::Ninjutso => false,
    };

    let (sensor_modes, sensor_mode_lock, can_turbo_20k, turbo_20k_lock, turbo_links_perf_mode) =
        match spec.brand {
            Brand::Pulsar => {
                let (modes, lock) = if info.sensor_mode.is_none() {
                    (Vec::new(), None)
                } else if let Some(reason) = pulsar_corded_lock_reason(spec, info) {
                    (Vec::new(), Some(reason))
                } else {
                    (vec![SensorMode::LowPower, SensorMode::HighSpeed], None)
                };
                (modes, lock, info.turbo_20k.is_some(), None, false)
            }
            Brand::Scyrox => {
                let modes = if info.sensor_mode.is_some() {
                    vec![SensorMode::Standard, SensorMode::Competitive]
                } else {
                    Vec::new()
                };
                let can_20k = sensor == SensorKind::Scyrox3955
                    && info.turbo_20k.is_some()
                    && info.sensor_mode.is_some();
                (modes, None, can_20k, None, can_20k)
            }
            Brand::Atk => {
                let tier = atk_perf_write_tier(info.cid_mid, info.atk_perf_marker_ok);
                let (modes, lock) = if info.sensor_mode.is_none() {
                    (Vec::new(), None)
                } else {
                    match tier {
                        AtkPerfWriteTier::ThreeTier => (
                            vec![
                                SensorMode::Standard,
                                SensorMode::Competitive,
                                SensorMode::Extreme,
                            ],
                            None,
                        ),
                        AtkPerfWriteTier::TwoTier => {
                            (vec![SensorMode::Standard, SensorMode::Competitive], None)
                        }
                        AtkPerfWriteTier::ReadOnly => {
                            (Vec::new(), Some(PerfLockReason::UnverifiedModel))
                        }
                    }
                };
                let (can_20k, lock_20k) = match (info.turbo_20k.is_some(), tier) {
                    (true, AtkPerfWriteTier::ThreeTier) => (true, None),
                    (true, _) => (false, Some(PerfLockReason::UnverifiedModel)),
                    (false, _) => (false, None),
                };
                (modes, lock, can_20k, lock_20k, false)
            }
            Brand::Wlmouse
            | Brand::Lamzu
            | Brand::Zowie
            | Brand::Mchose
            | Brand::Razer
            | Brand::Logitech
            | Brand::Vgn
            | Brand::Finalmouse
            | Brand::Rapoo
            | Brand::AsusRog
            | Brand::EndgameGear
            | Brand::Vaxee
            | Brand::Ninjutso => (Vec::new(), None, false, None, false),
        };

    WriteCaps {
        writable: true,
        can_edit_dpi: true,
        dpi_min,
        dpi_max,
        dpi_button_step,
        dpi_fine_step: dpi_fine_step(sensor),
        polling_rates,
        lod_tenths_mm: supported_lod_tenths(sensor),
        sleep_secs: supported_sleep_secs(spec.brand),
        debounce_presets_ms,
        debounce_max_ms,
        can_motion_sync: info.motion_sync.is_some(),
        can_angle_snapping: info.angle_snapping.is_some() && angle_register_verified,
        can_ripple_control: info.ripple_control.is_some(),
        sensor_modes,
        sensor_mode_lock,
        can_turbo_20k,
        turbo_20k_lock,
        turbo_links_perf_mode,
        readonly_notice: None,
    }
}

/// Plans exact 17-byte `cmd 0x07` write frame(s) with strict clamping & checksums, without HID I/O.
pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    let sensor = info.sensor_kind.unwrap_or(spec.default_sensor);
    let caps = write_capabilities(spec, info);
    let stage_count = info
        .dpi_stages
        .as_ref()
        .map(|s| s.len() as u8)
        .unwrap_or(8)
        .clamp(1, 8);

    match param {
        WriteParam::ActiveDpiStage(stage_1based) => {
            if stage_1based == 0 || stage_1based > stage_count {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let idx = stage_1based - 1;
            let frame = build_write_sealed_byte(FLASH_CURRENT_DPI, idx);
            Ok(PlannedWrite {
                summary: format!("CurrentDPI = stage {stage_1based} (idx {idx}) @ 0x0004"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DpiStageValue { stage, dpi } => {
            if stage == 0 || stage > stage_count {
                return Err(ProtocolError::InvalidParam("DPI stage out of range"));
            }
            let aligned = align_dpi(sensor, dpi);
            let rec = encode_dpi_stage(sensor, aligned)
                .ok_or(ProtocolError::InvalidParam("unsupported DPI for sensor"))?;
            let wide = rec.len() == 6;
            let base = if wide {
                FLASH_DPI_3955
            } else {
                FLASH_DPI_LEGACY
            };
            let addr = base + u16::from(stage - 1) * (rec.len() as u16);
            let frame = build_frame(CMD_WRITE_FLASH, addr, rec.len() as u8, &rec);
            Ok(PlannedWrite {
                summary: format!("DPI stage {stage} = {aligned} DPI @ 0x{addr:04X} ({sensor:?})"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::PollingRateHz(hz) => {
            if !caps.polling_rates.contains(&hz) {
                return Err(ProtocolError::InvalidParam(
                    "polling rate exceeds hardware limit or unsupported",
                ));
            }
            let code = encode_polling_rate(hz)
                .ok_or(ProtocolError::InvalidParam("unsupported polling rate"))?;
            let frame = build_write_sealed_byte(FLASH_REPORT_RATE, code);
            Ok(PlannedWrite {
                summary: format!("ReportRate = {hz} Hz (code 0x{code:02X}) @ 0x0000"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: true,
            })
        }
        WriteParam::LodTenthsMm(tenths) => {
            let code = encode_lod_tenths(sensor, tenths)
                .ok_or(ProtocolError::InvalidParam("unsupported LOD for sensor"))?;
            let frame = build_write_sealed_byte(FLASH_LOD, code);
            Ok(PlannedWrite {
                summary: format!(
                    "LOD = {:.1} mm (code 0x{code:02X}) @ 0x000A ({sensor:?})",
                    f32::from(tenths) / 10.0
                ),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SleepSecs(secs) => {
            if !is_valid_sleep_secs(spec.brand, secs) {
                return Err(ProtocolError::InvalidParam("unsupported sleep timeout"));
            }
            let units = (secs / 10) as u8;
            let f_sleep = build_write_sealed_byte(FLASH_SLEEP, units);
            let mut frames = vec![RawFrame::from_slice(&f_sleep)];
            let summary = if matches!(spec.brand, Brand::Pulsar | Brand::Scyrox) {
                // Verified in bbb.pulsar.gg `handleSleepTimeChange` & Scyrox S-Center:
                // sleep writes BOTH 0x00AD (SleepTime) and 0x00B7 (Performance).
                let f_perf = build_write_sealed_byte(FLASH_SLEEP_ALT, units);
                frames.push(RawFrame::from_slice(&f_perf));
                format!("AutoSleep = {secs}s (units {units}) @ 0x00AD + 0x00B7")
            } else {
                format!("AutoSleep = {secs}s (units {units}) @ 0x00AD")
            };
            Ok(PlannedWrite {
                summary,
                frames,
                needs_reconnect_delay: false,
            })
        }
        WriteParam::DebounceMs(ms) => {
            if ms > caps.debounce_max_ms {
                return Err(ProtocolError::InvalidParam("debounce exceeds hardware max"));
            }
            let frame = build_write_sealed_byte(FLASH_DEBOUNCE, ms);
            Ok(PlannedWrite {
                summary: format!("Debounce = {ms} ms @ 0x00A9"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::MotionSync(enabled) => {
            let val = u8::from(enabled);
            let frame = build_write_sealed_byte(FLASH_MOTION_SYNC, val);
            Ok(PlannedWrite {
                summary: format!("MotionSync = {enabled} @ 0x00AB"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::AngleSnapping(enabled) => {
            if spec.brand == Brand::Atk && info.cid_mid == Some((1, 3)) {
                return Err(ProtocolError::Unsupported(
                    "angle snapping write disabled on ATK A9",
                ));
            }
            let val = u8::from(enabled);
            let frame = build_write_sealed_byte(FLASH_ANGLE_SNAP, val);
            Ok(PlannedWrite {
                summary: format!("AngleSnapping = {enabled} @ 0x00AF"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::RippleControl(enabled) => {
            let val = u8::from(enabled);
            let frame = build_write_sealed_byte(FLASH_RIPPLE, val);
            Ok(PlannedWrite {
                summary: format!("RippleControl = {enabled} @ 0x00B1"),
                frames: vec![RawFrame::from_slice(&frame)],
                needs_reconnect_delay: false,
            })
        }
        WriteParam::SensorMode(mode) => {
            if !caps.sensor_modes.contains(&mode) {
                return Err(match caps.sensor_mode_lock {
                    Some(PerfLockReason::AutoCorded { .. }) => ProtocolError::Unsupported(
                        "Pulsar sensor mode is auto-locked to Corded while wired, >1000 Hz, or 20K Turbo is on",
                    ),
                    Some(PerfLockReason::UnverifiedModel) => ProtocolError::Unsupported(
                        "ATK sub-model sensor mode is read-only (unverified CID/MID)",
                    ),
                    _ => ProtocolError::InvalidParam("unsupported sensor mode for this device"),
                });
            }
            match spec.brand {
                Brand::Pulsar => {
                    let val = match mode {
                        SensorMode::LowPower => 0u8,
                        SensorMode::HighSpeed => 1u8,
                        _ => {
                            return Err(ProtocolError::InvalidParam(
                                "Pulsar supports only LP/HP at 0x00B9",
                            ));
                        }
                    };
                    let frame = build_write_sealed_byte(FLASH_SENSOR_MODE, val);
                    Ok(PlannedWrite {
                        summary: format!(
                            "Pulsar SensorMode = {} (code {val}) @ 0x00B9",
                            mode.cli_name()
                        ),
                        frames: vec![RawFrame::from_slice(&frame)],
                        needs_reconnect_delay: false,
                    })
                }
                Brand::Scyrox => {
                    let val = u8::from(mode == SensorMode::Competitive);
                    let mut frames = Vec::with_capacity(2);
                    let disabling_linked_20k = val == 0 && info.turbo_20k == Some(true);
                    if disabling_linked_20k {
                        let f_20k = build_write_sealed_byte(FLASH_SCYROX_20K, 0);
                        frames.push(RawFrame::from_slice(&f_20k));
                    }
                    let f_perf = build_write_sealed_byte(FLASH_PERF_STATE, val);
                    frames.push(RawFrame::from_slice(&f_perf));
                    let summary = if disabling_linked_20k {
                        format!(
                            "Scyrox SensorMode = {} (0x0008=0 + 0x00B5=0)",
                            mode.cli_name()
                        )
                    } else {
                        format!("Scyrox SensorMode = {} ({val}) @ 0x00B5", mode.cli_name())
                    };
                    Ok(PlannedWrite {
                        summary,
                        frames,
                        needs_reconnect_delay: false,
                    })
                }
                Brand::Atk => {
                    let three_tier = atk_perf_write_tier(info.cid_mid, info.atk_perf_marker_ok)
                        == AtkPerfWriteTier::ThreeTier;
                    let row = encode_atk_perf_row(mode, None, three_tier)
                        .ok_or(ProtocolError::InvalidParam("unsupported ATK sensor mode"))?;
                    let frame = build_frame(CMD_WRITE_FLASH, FLASH_PERF_STATE, 6, &row);
                    Ok(PlannedWrite {
                        summary: format!(
                            "ATK SensorMode = {} (code {}) @ 0x00B5 (6B)",
                            mode.cli_name(),
                            row[4]
                        ),
                        frames: vec![RawFrame::from_slice(&frame)],
                        needs_reconnect_delay: false,
                    })
                }
                Brand::Wlmouse
                | Brand::Lamzu
                | Brand::Zowie
                | Brand::Mchose
                | Brand::Razer
                | Brand::Logitech
                | Brand::Vgn
                | Brand::Finalmouse
                | Brand::Rapoo
                | Brand::AsusRog
                | Brand::EndgameGear
                | Brand::Vaxee
                | Brand::Ninjutso => Err(ProtocolError::Unsupported("sensor mode unsupported")),
            }
        }
        WriteParam::Turbo20k(enabled) => {
            if !caps.can_turbo_20k {
                return Err(ProtocolError::Unsupported(
                    "20K Turbo mode is not supported on this device",
                ));
            }
            let val = u8::from(enabled);
            match spec.brand {
                Brand::Pulsar => {
                    let frame = build_write_sealed_byte(FLASH_PERF_STATE, val);
                    Ok(PlannedWrite {
                        summary: format!("Pulsar 20K Turbo = {enabled} ({val}) @ 0x00B5"),
                        frames: vec![RawFrame::from_slice(&frame)],
                        needs_reconnect_delay: false,
                    })
                }
                Brand::Scyrox => {
                    let mut frames = Vec::with_capacity(2);
                    let enable_comp = enabled && info.sensor_mode != Some(SensorMode::Competitive);
                    if enable_comp {
                        let f_comp = build_write_sealed_byte(FLASH_PERF_STATE, 1);
                        frames.push(RawFrame::from_slice(&f_comp));
                    }
                    let f_20k = build_write_sealed_byte(FLASH_SCYROX_20K, val);
                    frames.push(RawFrame::from_slice(&f_20k));
                    let summary = if enable_comp {
                        "Scyrox 20K Turbo = true (auto-enable Competitive @ 0x00B5 + 0x0008)"
                            .to_string()
                    } else {
                        format!("Scyrox 20K Turbo = {enabled} ({val}) @ 0x0008")
                    };
                    Ok(PlannedWrite {
                        summary,
                        frames,
                        needs_reconnect_delay: false,
                    })
                }
                Brand::Atk => {
                    let target_mode = if enabled {
                        SensorMode::Extreme
                    } else {
                        SensorMode::Standard
                    };
                    let row = encode_atk_perf_row(target_mode, None, true)
                        .ok_or(ProtocolError::InvalidParam("unsupported ATK 20K mode"))?;
                    let frame = build_frame(CMD_WRITE_FLASH, FLASH_PERF_STATE, 6, &row);
                    Ok(PlannedWrite {
                        summary: format!("ATK 20K Turbo = {enabled} (mode {} @ 0x00B5 6B)", row[4]),
                        frames: vec![RawFrame::from_slice(&frame)],
                        needs_reconnect_delay: false,
                    })
                }
                Brand::Wlmouse
                | Brand::Lamzu
                | Brand::Zowie
                | Brand::Mchose
                | Brand::Razer
                | Brand::Logitech
                | Brand::Vgn
                | Brand::Finalmouse
                | Brand::Rapoo
                | Brand::AsusRog
                | Brand::EndgameGear
                | Brand::Vaxee
                | Brand::Ninjutso => Err(ProtocolError::Unsupported("sensor mode unsupported")),
            }
        }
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

fn query_identity_and_rate_cap(dev: &HidHandle) -> (Option<(u8, u8)>, Option<u16>) {
    // 1. Try `cmd 0x01` (Handshake / EncryptionData) first: returns (cid, mid, conn_type) so we
    //    obtain the exact hardware wired/wireless maximum polling rate directly from the device.
    let hs_req = build_handshake();
    let hs = send_and_match(dev, &hs_req, |frame| {
        if is_valid_reply(frame, CMD_HANDSHAKE) && frame[2] == 0 {
            let cid_mid = (frame[10] != 0 || frame[11] != 0).then_some((frame[10], frame[11]));
            let max_hz = decode_max_polling_rate(frame[12]);
            Some((cid_mid, max_hz))
        } else {
            None
        }
    });
    let (mut cid_mid, max_hz) = hs.unwrap_or((None, None));

    // 2. Fall back to `cmd 0x10` (ReadCIDMID) when handshake didn't yield CID/MID (e.g. ATK).
    if cid_mid.is_none() {
        let cidmid_req = build_simple(CMD_READ_CID_MID);
        cid_mid = send_and_match(dev, &cidmid_req, |frame| {
            if is_valid_reply(frame, CMD_READ_CID_MID)
                && frame[2] == 0
                && frame[5] >= 2
                && (frame[6] != 0 || frame[7] != 0)
            {
                Some((frame[6], frame[7]))
            } else {
                None
            }
        });
    }

    (cid_mid, max_hz)
}

/// Checks whether a validated `CMD_WRITE_FLASH (0x07)` reply acknowledges `req`.
///
/// IMPORTANT: CompX firmware (Pulsar Bibimbap / ATK / Scyrox) acknowledges `cmd 0x07` by echoing
/// the 17-byte write frame back with `frame[2] == 0x00` (identical to `req`!). Therefore write ACK
/// matching MUST NOT discard frames equal to `req`.
pub fn is_write_ack_reply(frame: &[u8], req: &[u8; FRAME_LEN]) -> bool {
    if !is_valid_reply(frame, CMD_WRITE_FLASH) || frame[2] != 0 {
        return false;
    }
    // Match official `bbb.pulsar.gg` `hs()` (which compares bytes 0..3 of the 16B body ->
    // frame[1..4]: cmd, status, addr_hi) while also accepting exact addr_lo when echoed.
    frame[3] == req[3] && (frame[4] == req[4] || frame[4] == 0)
}

/// Checks whether a freshly read `DriverInfo` matches the hardware target value of `param`.
/// If hardware readback already equals the target value, we must NEVER report a false write failure.
pub fn driver_info_matches_param(info: &DriverInfo, spec: &DeviceSpec, param: WriteParam) -> bool {
    let sensor = info.sensor_kind.unwrap_or(spec.default_sensor);
    match param {
        WriteParam::ActiveDpiStage(stage) => info.active_dpi_stage == Some(stage),
        WriteParam::DpiStageValue { stage, dpi } => {
            let expected = align_dpi(sensor, dpi);
            let stage_ok = info
                .dpi_stages
                .as_ref()
                .and_then(|v| v.get(usize::from(stage.saturating_sub(1))))
                .copied()
                == Some(expected);
            let active_ok =
                info.active_dpi_stage == Some(stage) && info.active_dpi == Some(expected);
            stage_ok || active_ok
        }
        WriteParam::PollingRateHz(hz) => info.polling_rate_hz == Some(hz),
        WriteParam::LodTenthsMm(tenths) => info
            .lod_mm
            .is_some_and(|mm| (mm * 10.0).round() as u8 == tenths),
        WriteParam::SleepSecs(secs) => info.sleep_secs == Some(secs),
        WriteParam::DebounceMs(ms) => info.debounce_ms == Some(ms),
        WriteParam::MotionSync(en) => info.motion_sync == Some(en),
        WriteParam::AngleSnapping(en) => info.angle_snapping == Some(en),
        WriteParam::RippleControl(en) => info.ripple_control == Some(en),
        WriteParam::SensorMode(mode) => info.sensor_mode == Some(mode),
        WriteParam::Turbo20k(en) => info.turbo_20k == Some(en),
    }
}

/// Checks `cmd 0x03` (`DeviceOnLine`) and waits while busy (`frame[10] == 1`), matching `bbb.pulsar.gg` `Cs()`.
fn wait_device_online(dev: &HidHandle, spec: &DeviceSpec) -> Result<(), ProtocolError> {
    let req = build_simple(CMD_ONLINE);
    for _ in 0..20 {
        let reply = send_and_match(dev, &req, |frame| {
            if is_valid_reply(frame, CMD_ONLINE) && frame[2] == 0 {
                Some((frame[6] == 1, frame[10] == 1))
            } else {
                None
            }
        });
        match reply {
            Some((_online, true)) => {
                // Dongle/mouse busy flag set: retry after 10 ms.
                thread::sleep(Duration::from_millis(10));
            }
            Some((true, false)) => return Ok(()),
            Some((false, false)) => {
                if spec.connection == ConnectionMode::Wired {
                    return Ok(());
                }
                return Err(ProtocolError::WriteFailed {
                    stage: "online",
                    detail: "mouse offline or sleeping",
                });
            }
            None => {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    Err(ProtocolError::WriteFailed {
        stage: "online",
        detail: "device busy timeout",
    })
}

/// Sends one `CMD_WRITE_FLASH (0x07)` frame directly via `dev.transact` (NOT `send_and_match`,
/// because CompX firmware echoes the exact 17-byte request frame as its valid ACK!), skipping any
/// unrelated interleaved input reports (`rx[0] != 0x08 || rx[1] != 0x07`).
fn send_write_frame_traced(dev: &HidHandle, req: &[u8; FRAME_LEN]) -> WriteTraceStep {
    let mut rx_frames: Vec<(u64, RawFrame)> = Vec::new();
    let started = Instant::now();
    let mut attempts = 0u8;

    for attempt in 1..=3u8 {
        attempts = attempt;
        let res = dev.transact(req, 350, |frame| {
            let elapsed_ms = started.elapsed().as_millis() as u64;
            rx_frames.push((elapsed_ms, RawFrame::from_slice(frame)));
            if is_write_ack_reply(frame, req) {
                Some(())
            } else {
                None
            }
        });
        if res.is_ok() {
            return WriteTraceStep {
                tx: RawFrame::from_slice(req),
                rx_frames,
                ack_matched: true,
                attempts,
            };
        }
        thread::sleep(Duration::from_millis(15));
    }

    WriteTraceStep {
        tx: RawFrame::from_slice(req),
        rx_frames,
        ack_matched: false,
        attempts,
    }
}

fn readback_after_write(
    coll: &HidCollection,
    spec: &DeviceSpec,
    needs_reconnect_delay: bool,
) -> Result<DriverInfo, ProtocolError> {
    if needs_reconnect_delay {
        // Polling-rate switches (e.g. 1K <-> 8K) may momentarily reset the wireless/USB link.
        thread::sleep(Duration::from_millis(200));
        for attempt in 0..3 {
            if let Ok(fresh) = read_driver_info(coll, spec)
                && fresh.polling_rate_hz.is_some()
            {
                return Ok(fresh);
            }
            // If USB re-enumerated on a new path, locate the matching device collection.
            if attempt >= 1 {
                for fresh_coll in enumerate_hid() {
                    if fresh_coll.vid == coll.vid
                        && fresh_coll.pid == coll.pid
                        && collection_matches(&fresh_coll, spec)
                        && let Ok(fresh) = read_driver_info(&fresh_coll, spec)
                        && fresh.polling_rate_hz.is_some()
                    {
                        return Ok(fresh);
                    }
                }
            }
            thread::sleep(Duration::from_millis(120));
        }
        read_driver_info(coll, spec)
    } else {
        thread::sleep(Duration::from_millis(25));
        match read_driver_info(coll, spec) {
            Ok(fresh) if fresh.polling_rate_hz.is_some() || fresh.active_dpi.is_some() => Ok(fresh),
            _ => {
                thread::sleep(Duration::from_millis(60));
                read_driver_info(coll, spec)
            }
        }
    }
}

/// Executes a verified CompX17 write with full TX/RX trace and hardware readback confirmation.
pub fn write_param_with_trace(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    let planned = plan_write(spec, info, param)?;
    let mut steps = Vec::with_capacity(planned.frames.len());
    let mut ack_error: Option<String> = None;

    {
        let dev = HidHandle::open_rw(coll)?;
        wait_device_online(&dev, spec)?;

        // ATK CompX firmware expects the 10-byte `0x00A9` advanced row read-modify-written as one row.
        let atk_advanced_offset = if spec.brand == Brand::Atk {
            match param {
                WriteParam::DebounceMs(_) => Some(0usize),
                WriteParam::MotionSync(_) => Some(2),
                WriteParam::SleepSecs(_) => Some(4),
                WriteParam::AngleSnapping(_) => Some(6),
                WriteParam::RippleControl(_) => Some(8),
                _ => None,
            }
        } else {
            None
        };

        if let Some(off) = atk_advanced_offset
            && let Some(mut row) = read_flash(&dev, FLASH_ADVANCED, 10)
            && row.len() == 10
            && let Some(first) = planned.frames.first()
            && first.as_slice().len() >= 8
        {
            let f = first.as_slice();
            row[off] = f[6];
            row[off + 1] = f[7];
            let frame = build_frame(CMD_WRITE_FLASH, FLASH_ADVANCED, 10, &row);
            let step = send_write_frame_traced(&dev, &frame);
            if !step.ack_matched {
                ack_error = Some("ACK timeout on ATK 0x00A9 row write".to_string());
            }
            steps.push(step);
        } else if spec.brand == Brand::Atk
            && let WriteParam::SensorMode(mode) = param
            && atk_perf_write_tier(info.cid_mid, info.atk_perf_marker_ok)
                == AtkPerfWriteTier::TwoTier
            && let Some(live_row) = read_flash(&dev, FLASH_PERF_STATE, 6)
            && let Some(patched) = encode_atk_perf_row(mode, Some(&live_row), false)
        {
            // Preserve live bytes `[0..4]` on 2-tier ATK CompX models (`A9 Plus NK` / `R1 Pro Max`).
            let frame = build_frame(CMD_WRITE_FLASH, FLASH_PERF_STATE, 6, &patched);
            let step = send_write_frame_traced(&dev, &frame);
            if !step.ack_matched {
                ack_error = Some("ACK timeout on ATK 0x00B5 6B write".to_string());
            }
            steps.push(step);
        } else {
            for raw in &planned.frames {
                let mut frame = [0u8; FRAME_LEN];
                frame.copy_from_slice(&raw.as_slice()[..FRAME_LEN]);
                let step = send_write_frame_traced(&dev, &frame);
                if !step.ack_matched && ack_error.is_none() {
                    ack_error = Some(format!("ACK timeout @ 0x{:02X}{:02X}", frame[3], frame[4]));
                }
                steps.push(step);
            }
        }
        // Handle drops and closes here before settle/readback.
    }

    let readback_info = readback_after_write(coll, spec, planned.needs_reconnect_delay).ok();
    let readback_matched = readback_info
        .as_ref()
        .is_some_and(|fresh| driver_info_matches_param(fresh, spec, param));

    Ok(WriteTraceReport {
        planned,
        steps,
        ack_error,
        readback_info,
        readback_matched,
    })
}

/// Executes a verified CompX17 write and reads back fresh `DriverInfo` to confirm hardware state.
/// Guarantee: if hardware readback confirms the target value, ALWAYS succeeds (never false-fails).
/// Never modifies battery smoothing cache.
pub fn write_param_and_readback(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    let report = write_param_with_trace(coll, spec, info, param)?;

    // Authoritative truth is hardware readback: if the mouse now holds the target value,
    // treat the write as 100% succeeded even if an RF ACK packet was dropped/delayed.
    if let Some(fresh) = report.readback_info {
        if report.readback_matched {
            return Ok(fresh);
        }
        if report.ack_error.is_some() {
            return Err(ProtocolError::WriteFailed {
                stage: "ack",
                detail: "no write ACK and readback unchanged",
            });
        }
        return Err(ProtocolError::WriteFailed {
            stage: "mismatch",
            detail: "hardware readback did not match target",
        });
    }

    Err(ProtocolError::WriteFailed {
        stage: if report.ack_error.is_some() {
            "ack"
        } else {
            "readback"
        },
        detail: "failed to read back hardware state after write",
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
pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    let dev = HidHandle::open_rw(coll)?;

    let online_req = build_simple(CMD_ONLINE);
    let online_res = send_and_match(&dev, &online_req, |frame| {
        parse_online_with_addr(frame)
            .map(|(on, addr)| (on, addr, RawFrame::from_slice(&frame[..FRAME_LEN])))
    });
    let (online, device_addr, raw_online) = match online_res {
        Some((on, addr, raw)) => {
            let clean_addr = (addr != [0, 0, 0]).then_some(addr);
            (Some(on), clean_addr, Some(raw))
        }
        None => (None, None, None),
    };
    // Only wireless dongles report RF-unlinked (`online == Some(false)`) for sleeping mice;
    // direct USB wired mice may report RF-unlinked while physically connected and charging.
    if spec.connection == ConnectionMode::Wireless && online == Some(false) {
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

    // 1. Identify exact model, sensor codec, and hardware max polling rate via Handshake / CID+MID.
    let mut sensor = spec.default_sensor;
    let (cid_mid, max_hz) = query_identity_and_rate_cap(&dev);
    info.cid_mid = cid_mid;
    info.max_polling_rate_hz = max_hz;
    if let Some((cid, mid)) = cid_mid
        && let Some((model_name, refined_sensor)) = refine_compx_identity(spec.brand, cid, mid)
    {
        info.detected_model = Some(model_name);
        sensor = refined_sensor;
    }
    info.sensor_kind = Some(sensor);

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
            info.polling_rate_hz = decode_polling_rate_for_spec(spec, rate_code);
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

    // 6. Sensor performance mode & 20K Turbo (brand-specific CompX registers, read-only on unverified models).
    let mut perf_raw = PerfRawDiag::default();
    match spec.brand {
        Brand::Pulsar => {
            // `0x00B5` (PerformanceState): Pulsar 20,000 FPS Turbo Mode (2B sealed).
            if let Some(raw) = read_flash(&dev, FLASH_PERF_STATE, 2) {
                perf_raw.set_turbo("0x00B5", &raw);
                if let Some(v) = unpack_sealed_byte(&raw).filter(|&v| v <= 1) {
                    info.turbo_20k = Some(v == 1);
                }
            }
            // `0x00B9` (SensorMode): `0=LP, 1=HP`; wired, >1kHz, or 20K Turbo auto-locks to `Corded`.
            if let Some(raw) = read_flash(&dev, FLASH_SENSOR_MODE, 2) {
                perf_raw.set_mode("0x00B9", &raw);
                if let Some(v) = unpack_sealed_byte(&raw).filter(|&v| v <= 1) {
                    info.pulsar_sensor_mode_raw = Some(v);
                    info.sensor_mode = resolve_pulsar_sensor_mode(spec, &info, v);
                }
            }
        }
        Brand::Scyrox => {
            // `0x00B5` (PerformanceState): Competitive Mode (`0=Standard, 1=Competitive`).
            if let Some(raw) = read_flash(&dev, FLASH_PERF_STATE, 2) {
                perf_raw.set_mode("0x00B5", &raw);
                if let Some(v) = unpack_sealed_byte(&raw).filter(|&v| v <= 1) {
                    info.sensor_mode = Some(if v == 1 {
                        SensorMode::Competitive
                    } else {
                        SensorMode::Standard
                    });
                }
            }
            // `0x0008` (Scyrox20K): 20,000 FPS toggle on 3955 (V8s) only; vendor reads raw byte 0.
            if sensor == SensorKind::Scyrox3955
                && let Some(raw) = read_flash(&dev, FLASH_SCYROX_20K, 2)
            {
                perf_raw.set_turbo("0x0008", &raw);
                if let Some(v) = unpack_sealed_byte(&raw)
                    .filter(|&v| v <= 1)
                    .or_else(|| raw.first().copied().filter(|&v| v <= 1))
                {
                    info.turbo_20k = Some(v == 1);
                }
            }
        }
        Brand::Atk => {
            // `0x00B5` (6B row): bytes `[2..4]` marker `[0x06, 0x4F]`, bytes `[4..6]` sealed mode `0/1/2`.
            if let Some(raw) = read_flash(&dev, FLASH_PERF_STATE, 6) {
                perf_raw.set_mode("0x00B5(6B)", &raw);
                if let Some((mode, marker_ok)) = decode_atk_perf_row(&raw) {
                    info.sensor_mode = Some(mode);
                    info.atk_perf_marker_ok = marker_ok;
                    if marker_ok {
                        info.turbo_20k = Some(mode == SensorMode::Extreme);
                    }
                }
            }
        }
        Brand::Wlmouse
        | Brand::Lamzu
        | Brand::Zowie
        | Brand::Mchose
        | Brand::Razer
        | Brand::Logitech
        | Brand::Vgn
        | Brand::Finalmouse
        | Brand::Rapoo
        | Brand::AsusRog
        | Brand::EndgameGear
        | Brand::Vaxee
        | Brand::Ninjutso => {}
    }
    if !perf_raw.is_empty() {
        info.perf_raw = Some(perf_raw);
    }

    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ProtocolKind;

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

    fn tenz_2_spec_and_info(wired: bool, max_hz: Option<u16>) -> (DeviceSpec, DriverInfo) {
        let spec = DeviceSpec {
            vid: 0x3710,
            pid: if wired { 0x7602 } else { 0x5504 },
            default_name: "Pulsar TenZ 2.0 Mini Misty Blue",
            brand: Brand::Pulsar,
            connection: if wired {
                ConnectionMode::Wired
            } else {
                ConnectionMode::Wireless
            },
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::Pulsar3955,
        };
        let info = DriverInfo {
            detected_model: Some("Pulsar TenZ 2.0 Mini Misty Blue"),
            active_dpi: Some(800),
            active_dpi_stage: Some(2),
            dpi_stages: Some(vec![400, 800, 1600, 3200, 6400, 12800]),
            polling_rate_hz: Some(if wired { 1000 } else { 2000 }),
            lod_mm: Some(0.7),
            sleep_secs: Some(30),
            debounce_ms: Some(4),
            motion_sync: Some(false),
            angle_snapping: Some(false),
            ripple_control: Some(false),
            active_profile: Some(1),
            mouse_firmware: Some("v5.09".into()),
            dongle_firmware: Some("v5.08".into()),
            sensor_kind: Some(SensorKind::Pulsar3955),
            max_polling_rate_hz: max_hz,
            cid_mid: Some((87, 107)),
            ..Default::default()
        };
        (spec, info)
    }

    #[test]
    fn encodes_dpi_records_matching_official_js_and_hardware_captures() {
        // Pulsar XS-1 (`pulsar x1`, X2H CrazyLight): exact match against all 6 hardware captures
        assert_eq!(
            encode_dpi_stage(SensorKind::PulsarX1, 400).unwrap(),
            vec![0x27, 0x27, 0x00, 0x07]
        );
        assert_eq!(
            encode_dpi_stage(SensorKind::PulsarX1, 800).unwrap(),
            vec![0x4F, 0x4F, 0x00, 0xB7]
        );
        assert_eq!(
            encode_dpi_stage(SensorKind::PulsarX1, 1600).unwrap(),
            vec![0x9F, 0x9F, 0x00, 0x17]
        );
        assert_eq!(
            encode_dpi_stage(SensorKind::PulsarX1, 3200).unwrap(),
            vec![0x3F, 0x3F, 0x44, 0x93]
        );
        assert_eq!(
            encode_dpi_stage(SensorKind::PulsarX1, 6400).unwrap(),
            vec![0x7F, 0x7F, 0x88, 0xCF]
        );
        assert_eq!(
            encode_dpi_stage(SensorKind::PulsarX1, 12800).unwrap(),
            vec![0x37, 0x37, 0x22, 0xC5]
        );
        // High-range >30000 (dpiEx = 0x33) round-trips cleanly
        let high = encode_dpi_stage(SensorKind::PulsarX1, 32000).unwrap();
        assert_eq!(decode_dpi_stage(SensorKind::PulsarX1, &high), Some(32000));

        // Pulsar XS-2 (`3955`, TenZ 2.0): exact match against official sensor.json (step = 1)
        assert_eq!(
            encode_dpi_stage(SensorKind::Pulsar3955, 400).unwrap(),
            vec![0x8F, 0x01, 0x8F, 0x01, 0x00, 0x35]
        );
        assert_eq!(
            encode_dpi_stage(SensorKind::Pulsar3955, 1600).unwrap(),
            vec![0x3F, 0x06, 0x3F, 0x06, 0x00, 0xCB]
        );
        // Fine 10-step & 1-step precision on TenZ 2.0
        for &dpi in &[50u32, 790, 800, 810, 815, 1650, 42000] {
            let rec = encode_dpi_stage(SensorKind::Pulsar3955, dpi).unwrap();
            assert_eq!(decode_dpi_stage(SensorKind::Pulsar3955, &rec), Some(dpi));
        }

        // Scyrox 3955 high-band 50,000 DPI matches `scyrox-v8s-testing.md` capture
        assert_eq!(
            encode_dpi_stage(SensorKind::Scyrox3955, 50000).unwrap(),
            vec![0xA7, 0x61, 0xA7, 0x61, 0x11, 0x34]
        );

        // 50-step sensor clamping & stepping
        assert_eq!(align_dpi(SensorKind::Pulsar3950, 810), 800);
        assert_eq!(align_dpi(SensorKind::Pulsar3950, 830), 850);
        assert_eq!(step_dpi(SensorKind::Pulsar3950, 800, 1), 850);
        assert_eq!(step_dpi(SensorKind::Pulsar3955, 800, 1), 810);
        assert_eq!(step_dpi(SensorKind::Pulsar3955, 800, -1), 790);
        assert_eq!(step_dpi(SensorKind::PulsarX1, 10000, 1), 10050);
        assert_eq!(step_dpi(SensorKind::PulsarX1, 10050, -1), 10000);
    }

    #[test]
    fn plans_exact_17b_write_frames_matching_bbb_pulsar_gg_js() {
        let (spec, info) = tenz_2_spec_and_info(false, Some(8000));

        // 1. Polling rate 2000 Hz (`_i(2000)` -> addr 0x0000, sealed [0x10, 0x45], csum 0xEF)
        let poll = plan_write(&spec, &info, WriteParam::PollingRateHz(2000)).unwrap();
        assert!(poll.needs_reconnect_delay);
        assert_eq!(poll.frames.len(), 1);
        assert_eq!(
            poll.frames[0].as_slice(),
            &[
                0x08, 0x07, 0x00, 0x00, 0x00, 0x02, 0x10, 0x45, 0, 0, 0, 0, 0, 0, 0, 0, 0xEF
            ]
        );
        assert!(is_valid_reply(poll.frames[0].as_slice(), CMD_WRITE_FLASH));

        // 2. Active DPI stage 2 -> 0-based index 1 (`wi(1)` -> addr 0x0004, [0x01, 0x54], csum 0xEB)
        let stg = plan_write(&spec, &info, WriteParam::ActiveDpiStage(2)).unwrap();
        assert_eq!(
            stg.frames[0].as_slice(),
            &[
                0x08, 0x07, 0x00, 0x00, 0x04, 0x02, 0x01, 0x54, 0, 0, 0, 0, 0, 0, 0, 0, 0xEB
            ]
        );

        // 3. Stage 2 DPI = 810 (`Mi(1, 810)` -> addr 0x1B06, [0x29, 0x03, 0x29, 0x03, 0x00, 0xFD], csum 0xCA)
        let dpi = plan_write(
            &spec,
            &info,
            WriteParam::DpiStageValue { stage: 2, dpi: 810 },
        )
        .unwrap();
        assert_eq!(
            dpi.frames[0].as_slice(),
            &[
                0x08, 0x07, 0x00, 0x1B, 0x06, 0x06, 0x29, 0x03, 0x29, 0x03, 0x00, 0xFD, 0, 0, 0, 0,
                0xCA
            ]
        );

        // 4. LOD 0.7..=1.7 mm (11 stops on Pulsar3955) + 0.7/1.0/2.0 mm on PulsarX1
        let lod = plan_write(&spec, &info, WriteParam::LodTenthsMm(17)).unwrap();
        assert_eq!(
            lod.frames[0].as_slice()[3..8],
            [0x00, 0x0A, 0x02, 11, 0x55 - 11]
        );
        assert!(is_valid_reply(lod.frames[0].as_slice(), CMD_WRITE_FLASH));
        assert_eq!(encode_lod_tenths(SensorKind::PulsarX1, 7), Some(0x03));
        assert_eq!(encode_lod_tenths(SensorKind::PulsarX1, 10), Some(0x01));
        assert_eq!(encode_lod_tenths(SensorKind::PulsarX1, 20), Some(0x02));

        // 5. Pulsar Auto Sleep = 30s double-writes BOTH 0x00AD and 0x00B7 (`units = 3`)
        let sleep = plan_write(&spec, &info, WriteParam::SleepSecs(30)).unwrap();
        assert_eq!(sleep.frames.len(), 2);
        assert_eq!(
            sleep.frames[0].as_slice()[3..8],
            [0x00, 0xAD, 0x02, 0x03, 0x52]
        );
        assert_eq!(
            sleep.frames[1].as_slice()[3..8],
            [0x00, 0xB7, 0x02, 0x03, 0x52]
        );
        assert!(is_valid_reply(sleep.frames[0].as_slice(), CMD_WRITE_FLASH));
        assert!(is_valid_reply(sleep.frames[1].as_slice(), CMD_WRITE_FLASH));

        // 6. Debounce 4 ms @ 0x00A9; >15 ms rejected
        let deb = plan_write(&spec, &info, WriteParam::DebounceMs(4)).unwrap();
        assert_eq!(
            deb.frames[0].as_slice()[3..8],
            [0x00, 0xA9, 0x02, 0x04, 0x51]
        );
        assert!(plan_write(&spec, &info, WriteParam::DebounceMs(16)).is_err());

        // 7. Sensor switches @ 0x00AB, 0x00AF, 0x00B1
        let ms = plan_write(&spec, &info, WriteParam::MotionSync(true)).unwrap();
        assert_eq!(
            ms.frames[0].as_slice()[3..8],
            [0x00, 0xAB, 0x02, 0x01, 0x54]
        );
        let ang = plan_write(&spec, &info, WriteParam::AngleSnapping(true)).unwrap();
        assert_eq!(
            ang.frames[0].as_slice()[3..8],
            [0x00, 0xAF, 0x02, 0x01, 0x54]
        );
        let rip = plan_write(&spec, &info, WriteParam::RippleControl(true)).unwrap();
        assert_eq!(
            rip.frames[0].as_slice()[3..8],
            [0x00, 0xB1, 0x02, 0x01, 0x54]
        );

        // 8. Wired 1K hardware cap blocks 2000/4000/8000 Hz writes
        let (wired_spec, wired_info) = tenz_2_spec_and_info(true, Some(1000));
        assert!(plan_write(&wired_spec, &wired_info, WriteParam::PollingRateHz(1000)).is_ok());
        assert!(plan_write(&wired_spec, &wired_info, WriteParam::PollingRateHz(2000)).is_err());

        // 9. All 3 6-byte `0x1B00` 3955 sensors unlock native 1-DPI precision (`±1` & `±10`)
        assert_eq!(dpi_fine_step(SensorKind::Pulsar3955), Some(1));
        assert_eq!(dpi_fine_step(SensorKind::Scyrox3955), Some(1));
        assert_eq!(dpi_fine_step(SensorKind::AtkPaw3955Master), Some(1));
        assert_eq!(align_dpi(SensorKind::Scyrox3955, 783), 783);
        assert_eq!(align_dpi(SensorKind::Scyrox3955, 42_001), 42_002);
        assert_eq!(step_dpi_by(SensorKind::Scyrox3955, 42_000, 1), 42_002);
        assert_eq!(step_dpi_by(SensorKind::Scyrox3955, 42_002, -1), 42_000);
        assert_eq!(align_dpi(SensorKind::AtkPaw3955Master, 813), 813);
        let s3955_rec = encode_dpi_stage(SensorKind::Scyrox3955, 783).unwrap();
        assert_eq!(
            decode_dpi_stage(SensorKind::Scyrox3955, &s3955_rec),
            Some(783)
        );
        let atk_master_rec = encode_dpi_stage(SensorKind::AtkPaw3955Master, 813).unwrap();
        assert_eq!(
            decode_dpi_stage(SensorKind::AtkPaw3955Master, &atk_master_rec),
            Some(813)
        );

        // 10. Exact 17B echo of `cmd 0x07` MUST be accepted as a valid write ACK (root cause fix!)
        let mut req_stage = [0u8; FRAME_LEN];
        req_stage.copy_from_slice(stg.frames[0].as_slice());
        assert!(is_write_ack_reply(&req_stage, &req_stage));
        // Unrelated notification frame (e.g. cmd 0x0A StatusChanged) must be skipped, not matched
        let notify = build_frame(0x0A, 0x0000, 1, &[0x01]);
        assert!(!is_write_ack_reply(&notify, &req_stage));
        // Non-zero status byte (0x01 error) must be rejected
        let mut err_ack = req_stage;
        err_ack[2] = 0x01;
        err_ack[16] = checksum(&err_ack[..16]);
        assert!(!is_write_ack_reply(&err_ack, &req_stage));

        // 11. Hardware readback matcher confirms target parameter accurately
        assert!(driver_info_matches_param(
            &info,
            &spec,
            WriteParam::ActiveDpiStage(2)
        ));
        assert!(!driver_info_matches_param(
            &info,
            &spec,
            WriteParam::ActiveDpiStage(4)
        ));
        assert!(driver_info_matches_param(
            &info,
            &spec,
            WriteParam::DpiStageValue { stage: 2, dpi: 800 }
        ));
        assert!(driver_info_matches_param(
            &info,
            &spec,
            WriteParam::PollingRateHz(2000)
        ));
        assert!(driver_info_matches_param(
            &info,
            &spec,
            WriteParam::LodTenthsMm(7)
        ));
        assert!(driver_info_matches_param(
            &info,
            &spec,
            WriteParam::SleepSecs(30)
        ));
        assert!(driver_info_matches_param(
            &info,
            &spec,
            WriteParam::DebounceMs(4)
        ));
        assert!(driver_info_matches_param(
            &info,
            &spec,
            WriteParam::MotionSync(false)
        ));
    }

    #[test]
    fn steps_dpi_by_coarse_and_fine_deltas_with_clamping() {
        assert_eq!(dpi_fine_step(SensorKind::Pulsar3955), Some(1));
        assert_eq!(dpi_fine_step(SensorKind::PulsarX1), None);
        assert_eq!(dpi_fine_step(SensorKind::Pulsar3950), None);
        assert_eq!(dpi_fine_step(SensorKind::AtkUltra), None);

        // 1-DPI sensor (Pulsar 3955): supports ±1 and ±10 with strict [50, 42000] clamping.
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 780, -10), 770);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 780, -1), 779);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 780, 1), 781);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 780, 10), 790);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 55, -10), 50);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 50, -1), 50);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 41_995, 10), 42_000);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3955, 42_000, 1), 42_000);

        // Multi-range 10/50-step sensors stay aligned to hardware steps.
        assert_eq!(step_dpi_by(SensorKind::PulsarX1, 10_000, 10), 10_050);
        assert_eq!(step_dpi_by(SensorKind::Pulsar3950, 800, 50), 850);
    }

    #[test]
    fn perf_mode_and_turbo_20k_codec_linkage_and_guards_match_official_protocols() {
        // 1. Pulsar TenZ 2.0 wireless @ 1000 Hz + 20K OFF: SensorMode (0x00B9 LP/HP) & Turbo 20K (0x00B5) writable.
        let (spec_wl, mut info_wl) = tenz_2_spec_and_info(false, Some(8000));
        info_wl.polling_rate_hz = Some(1000);
        info_wl.turbo_20k = Some(false);
        info_wl.sensor_mode = resolve_pulsar_sensor_mode(&spec_wl, &info_wl, 1);
        assert_eq!(info_wl.sensor_mode, Some(SensorMode::HighSpeed));
        assert_eq!(
            resolve_pulsar_sensor_mode(&spec_wl, &info_wl, 0),
            Some(SensorMode::LowPower)
        );
        let caps_1k = write_capabilities(&spec_wl, &info_wl);
        assert_eq!(
            caps_1k.sensor_modes,
            vec![SensorMode::LowPower, SensorMode::HighSpeed]
        );
        assert_eq!(caps_1k.sensor_mode_lock, None);
        assert!(caps_1k.can_turbo_20k);
        assert!(!caps_1k.turbo_links_perf_mode);

        let p_lp = plan_write(
            &spec_wl,
            &info_wl,
            WriteParam::SensorMode(SensorMode::LowPower),
        )
        .unwrap();
        assert_eq!(p_lp.frames.len(), 1);
        let f_lp = p_lp.frames[0].as_slice();
        assert_eq!(
            &f_lp[..8],
            &[0x08, CMD_WRITE_FLASH, 0x00, 0x00, 0xB9, 0x02, 0x00, 0x55]
        );
        assert!(is_valid_reply(f_lp, CMD_WRITE_FLASH));

        let p_turbo = plan_write(&spec_wl, &info_wl, WriteParam::Turbo20k(true)).unwrap();
        let f_turbo = p_turbo.frames[0].as_slice();
        assert_eq!(
            &f_turbo[..8],
            &[0x08, CMD_WRITE_FLASH, 0x00, 0x00, 0xB5, 0x02, 0x01, 0x54]
        );
        assert!(is_valid_reply(f_turbo, CMD_WRITE_FLASH));

        // 2a. Pulsar wireless @ 1000 Hz + 20K ON: hardware locks SensorMode to Corded, Turbo 20K stays writable!
        info_wl.turbo_20k = Some(true);
        info_wl.sensor_mode = resolve_pulsar_sensor_mode(&spec_wl, &info_wl, 0);
        assert_eq!(info_wl.sensor_mode, Some(SensorMode::Corded));
        let caps_1k_20k = write_capabilities(&spec_wl, &info_wl);
        assert!(caps_1k_20k.sensor_modes.is_empty());
        assert_eq!(
            caps_1k_20k.sensor_mode_lock,
            Some(PerfLockReason::AutoCorded {
                wired: false,
                high_poll: false,
                turbo_20k: true,
            })
        );
        assert!(caps_1k_20k.can_turbo_20k);
        assert!(
            plan_write(
                &spec_wl,
                &info_wl,
                WriteParam::SensorMode(SensorMode::HighSpeed)
            )
            .is_err()
        );
        assert!(plan_write(&spec_wl, &info_wl, WriteParam::Turbo20k(false)).is_ok());

        // 2b. Pulsar wireless @ 2000 Hz + 20K OFF: locked by high_poll alone.
        info_wl.polling_rate_hz = Some(2000);
        info_wl.turbo_20k = Some(false);
        info_wl.sensor_mode = resolve_pulsar_sensor_mode(&spec_wl, &info_wl, 1);
        assert_eq!(info_wl.sensor_mode, Some(SensorMode::Corded));
        let caps_2k = write_capabilities(&spec_wl, &info_wl);
        assert!(caps_2k.sensor_modes.is_empty());
        assert_eq!(
            caps_2k.sensor_mode_lock,
            Some(PerfLockReason::AutoCorded {
                wired: false,
                high_poll: true,
                turbo_20k: false,
            })
        );
        assert!(caps_2k.can_turbo_20k);
        assert!(
            plan_write(
                &spec_wl,
                &info_wl,
                WriteParam::SensorMode(SensorMode::HighSpeed)
            )
            .is_err()
        );
        assert!(plan_write(&spec_wl, &info_wl, WriteParam::Turbo20k(true)).is_ok());

        // 2c. Pulsar wireless @ 2000 Hz + 20K ON: reports both high_poll & turbo_20k triggers.
        info_wl.turbo_20k = Some(true);
        assert_eq!(
            write_capabilities(&spec_wl, &info_wl).sensor_mode_lock,
            Some(PerfLockReason::AutoCorded {
                wired: false,
                high_poll: true,
                turbo_20k: true,
            })
        );

        // 2d. Pulsar wired USB: locked by wired trigger.
        let (spec_wired, mut info_wired) = tenz_2_spec_and_info(true, Some(8000));
        info_wired.turbo_20k = Some(false);
        info_wired.sensor_mode = resolve_pulsar_sensor_mode(&spec_wired, &info_wired, 0);
        assert_eq!(info_wired.sensor_mode, Some(SensorMode::Corded));
        assert!(is_pulsar_corded_locked(&spec_wired, &info_wired));
        assert_eq!(
            write_capabilities(&spec_wired, &info_wired).sensor_mode_lock,
            Some(PerfLockReason::AutoCorded {
                wired: true,
                high_poll: false,
                turbo_20k: false,
            })
        );
        assert!(
            plan_write(
                &spec_wired,
                &info_wired,
                WriteParam::SensorMode(SensorMode::LowPower)
            )
            .is_err()
        );

        // 3. Scyrox CompX 3554 (V8s Scyrox3955): bidirectional linkage between 0x00B5 Competitive & 0x0008 20K.
        let scyrox_v8s_spec = DeviceSpec {
            vid: 0x3554,
            pid: 0xF515,
            default_name: "Scyrox V8s",
            brand: Brand::Scyrox,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::Scyrox3955,
        };
        let mut scyrox_info = DriverInfo {
            sensor_kind: Some(SensorKind::Scyrox3955),
            polling_rate_hz: Some(2000),
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: Some(false),
            ..Default::default()
        };
        let sc_caps = write_capabilities(&scyrox_v8s_spec, &scyrox_info);
        assert_eq!(
            sc_caps.sensor_modes,
            vec![SensorMode::Standard, SensorMode::Competitive]
        );
        assert!(sc_caps.can_turbo_20k);
        assert!(sc_caps.turbo_links_perf_mode);

        // Enabling 20K while Standard queues [0x00B5=1, 0x0008=1]
        let sc_on = plan_write(&scyrox_v8s_spec, &scyrox_info, WriteParam::Turbo20k(true)).unwrap();
        assert_eq!(sc_on.frames.len(), 2);
        assert_eq!(
            &sc_on.frames[0].as_slice()[..8],
            &[0x08, CMD_WRITE_FLASH, 0x00, 0x00, 0xB5, 0x02, 0x01, 0x54]
        );
        assert_eq!(
            &sc_on.frames[1].as_slice()[..8],
            &[0x08, CMD_WRITE_FLASH, 0x00, 0x00, 0x08, 0x02, 0x01, 0x54]
        );
        assert!(is_valid_reply(sc_on.frames[0].as_slice(), CMD_WRITE_FLASH));
        assert!(is_valid_reply(sc_on.frames[1].as_slice(), CMD_WRITE_FLASH));

        // Disabling Competitive while 20K is ON queues [0x0008=0, 0x00B5=0]
        scyrox_info.sensor_mode = Some(SensorMode::Competitive);
        scyrox_info.turbo_20k = Some(true);
        let sc_off = plan_write(
            &scyrox_v8s_spec,
            &scyrox_info,
            WriteParam::SensorMode(SensorMode::Standard),
        )
        .unwrap();
        assert_eq!(sc_off.frames.len(), 2);
        assert_eq!(
            &sc_off.frames[0].as_slice()[..8],
            &[0x08, CMD_WRITE_FLASH, 0x00, 0x00, 0x08, 0x02, 0x00, 0x55]
        );
        assert_eq!(
            &sc_off.frames[1].as_slice()[..8],
            &[0x08, CMD_WRITE_FLASH, 0x00, 0x00, 0xB5, 0x02, 0x00, 0x55]
        );

        // Legacy Scyrox3950 (`F5F7`) lacks 0x0008 20K capability
        let scyrox_3950_spec = DeviceSpec {
            pid: 0xF5F7,
            default_sensor: SensorKind::Scyrox3950,
            ..scyrox_v8s_spec
        };
        let sc_3950_info = DriverInfo {
            sensor_kind: Some(SensorKind::Scyrox3950),
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: None,
            ..Default::default()
        };
        assert!(!write_capabilities(&scyrox_3950_spec, &sc_3950_info).can_turbo_20k);
        assert!(plan_write(&scyrox_3950_spec, &sc_3950_info, WriteParam::Turbo20k(true)).is_err());

        // 4. ATK CompX (373B): 0x00B5 6B row codec, marker preservation & unverified CID/MID guard.
        assert_eq!(
            decode_atk_perf_row(&[0x00, 0x55, 0x06, 0x4F, 0x00, 0x55]),
            Some((SensorMode::Standard, true))
        );
        assert_eq!(
            decode_atk_perf_row(&[0x00, 0x55, 0x06, 0x4F, 0x01, 0x54]),
            Some((SensorMode::Competitive, true))
        );
        assert_eq!(
            decode_atk_perf_row(&[0x00, 0x55, 0x06, 0x4F, 0x02, 0x53]),
            Some((SensorMode::Extreme, true))
        );
        // Corrupted seal must be rejected
        assert_eq!(
            decode_atk_perf_row(&[0x00, 0x55, 0x06, 0x4F, 0x02, 0x00]),
            None
        );
        // Preserving live sibling prefix bytes [0..4] on 2-tier row encode
        let preserved = encode_atk_perf_row(
            SensorMode::Competitive,
            Some(&[0x11, 0x44, 0x22, 0x33, 0x00, 0x55]),
            false,
        );
        assert_eq!(preserved, Some([0x11, 0x44, 0x22, 0x33, 0x01, 0x54]));

        let atk_spec = DeviceSpec {
            vid: 0x373B,
            pid: 0x10B0,
            default_name: "ATK F1 Ultimate 2.0",
            brand: Brand::Atk,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::AtkPaw3955Master,
        };
        let atk_f1_ult = DriverInfo {
            sensor_kind: Some(SensorKind::AtkPaw3955Master),
            cid_mid: Some((1, 8)),
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: Some(false),
            atk_perf_marker_ok: true,
            ..Default::default()
        };
        let atk_caps = write_capabilities(&atk_spec, &atk_f1_ult);
        assert_eq!(
            atk_caps.sensor_modes,
            vec![
                SensorMode::Standard,
                SensorMode::Competitive,
                SensorMode::Extreme
            ]
        );
        assert!(atk_caps.can_turbo_20k);
        assert_eq!(atk_caps.turbo_20k_lock, None);
        let atk_plan = plan_write(
            &atk_spec,
            &atk_f1_ult,
            WriteParam::SensorMode(SensorMode::Extreme),
        )
        .unwrap();
        let atk_turbo_plan =
            plan_write(&atk_spec, &atk_f1_ult, WriteParam::Turbo20k(true)).unwrap();
        assert_eq!(
            atk_turbo_plan.frames[0].as_slice(),
            atk_plan.frames[0].as_slice()
        );
        assert_eq!(
            &atk_plan.frames[0].as_slice()[..12],
            &[
                0x08,
                CMD_WRITE_FLASH,
                0x00,
                0x00,
                0xB5,
                0x06,
                0x00,
                0x55,
                0x06,
                0x4F,
                0x02,
                0x53
            ]
        );
        assert!(is_valid_reply(
            atk_plan.frames[0].as_slice(),
            CMD_WRITE_FLASH
        ));

        // Verified 2-tier model `(2, 83)` allows Standard/Competitive only, rejects Extreme & Turbo20k.
        let atk_2tier = DriverInfo {
            cid_mid: Some((2, 83)),
            sensor_mode: Some(SensorMode::Standard),
            turbo_20k: None,
            atk_perf_marker_ok: false,
            ..atk_f1_ult.clone()
        };
        assert_eq!(
            write_capabilities(&atk_spec, &atk_2tier).sensor_modes,
            vec![SensorMode::Standard, SensorMode::Competitive]
        );
        assert!(!write_capabilities(&atk_spec, &atk_2tier).can_turbo_20k);
        assert!(
            plan_write(
                &atk_spec,
                &atk_2tier,
                WriteParam::SensorMode(SensorMode::Extreme)
            )
            .is_err()
        );
        assert!(plan_write(&atk_spec, &atk_2tier, WriteParam::Turbo20k(true)).is_err());

        // Unverified ATK sub-model `(1, 59)` stays strictly read-only for both SensorMode & Turbo20k!
        let atk_unverified = DriverInfo {
            cid_mid: Some((1, 59)),
            sensor_mode: Some(SensorMode::Competitive),
            turbo_20k: Some(false),
            atk_perf_marker_ok: true,
            ..atk_f1_ult
        };
        let unv_caps = write_capabilities(&atk_spec, &atk_unverified);
        assert!(unv_caps.sensor_modes.is_empty());
        assert!(!unv_caps.can_turbo_20k);
        assert_eq!(
            unv_caps.sensor_mode_lock,
            Some(PerfLockReason::UnverifiedModel)
        );
        assert_eq!(
            unv_caps.turbo_20k_lock,
            Some(PerfLockReason::UnverifiedModel)
        );
        assert!(plan_write(&atk_spec, &atk_unverified, WriteParam::Turbo20k(true)).is_err());
        assert!(
            plan_write(
                &atk_spec,
                &atk_unverified,
                WriteParam::SensorMode(SensorMode::Standard)
            )
            .is_err()
        );

        // Early LAMZU 3554 (`F50D` 1K receiver): strictly enforces 1000 Hz ceiling, decodes 0x10 as 1000 Hz,
        // and uses 1.0 / 2.0 mm LOD stops.
        let lamzu_1k = DeviceSpec {
            vid: 0x3554,
            pid: 0xF50D,
            default_name: "LAMZU 1K Receiver",
            brand: Brand::Lamzu,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::Lamzu3395,
        };
        assert_eq!(decode_polling_rate_for_spec(&lamzu_1k, 0x10), Some(1000));
        assert_eq!(decode_lod_mm(SensorKind::Lamzu3395, 0x01), Some(1.0));
        assert_eq!(decode_lod_mm(SensorKind::Lamzu3395, 0x02), Some(2.0));
        assert_eq!(decode_lod_mm(SensorKind::Lamzu3395, 0x03), None);
        let lamzu_info = DriverInfo {
            sensor_kind: Some(SensorKind::Lamzu3395),
            max_polling_rate_hz: Some(4000),
            polling_rate_hz: Some(1000),
            ..Default::default()
        };
        let lamzu_caps = write_capabilities(&lamzu_1k, &lamzu_info);
        assert_eq!(lamzu_caps.polling_rates, vec![125, 250, 500, 1000]);
        assert_eq!(lamzu_caps.lod_tenths_mm, vec![10, 20]);

        // VGN / VXE 1K receiver (`373B:104D` MAD R 1K) strictly capped at 1000 Hz; `391D` stays read-only
        let vxe_1k = DeviceSpec {
            vid: 0x373B,
            pid: 0x104D,
            default_name: "VXE MAD R (1K)",
            brand: Brand::Vgn,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::Vgn3395,
        };
        let vxe_caps = write_capabilities(
            &vxe_1k,
            &DriverInfo {
                sensor_kind: Some(SensorKind::Vgn3395),
                max_polling_rate_hz: Some(8000),
                ..Default::default()
            },
        );
        assert!(vxe_caps.writable);
        assert_eq!(vxe_caps.polling_rates, vec![125, 250, 500, 1000]);

        let vgn_391d = DeviceSpec {
            vid: crate::registry::VID_VGN_391D,
            pid: 0x102D,
            default_name: "VGN Dragonfly F2 MasterGT",
            brand: Brand::Vgn,
            connection: ConnectionMode::Wireless,
            protocol: ProtocolKind::Compx17,
            default_sensor: SensorKind::Vgn3395,
        };
        let ro_caps = write_capabilities(&vgn_391d, &DriverInfo::default());
        assert!(!ro_caps.writable);
        assert_eq!(
            ro_caps.readonly_notice,
            Some(crate::protocol::ReadOnlyNotice::ReadOnlySubmodel)
        );
    }
}
