//! Protocol dispatcher enforcing strict separation between:
//! - `read_battery()`: minimal battery + charging command (for low-power background polling).
//! - `read_driver_info()`: full driver parameters (DPI, polling rate, LOD, sleep, firmware, etc.).
//!
//! Each call opens a short-lived Win32 HID handle and immediately closes it before returning.

pub mod compx17;
pub mod nordic54;
pub mod scyrox64;

use std::fmt;

use crate::hid::{HidCollection, HidError};
use crate::registry::{Brand, ConnectionMode, DeviceSpec, ProtocolKind, SensorKind};

/// Fixed-size zero-heap raw HID reply snapshot captured during `read_battery()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawFrame {
    pub bytes: [u8; 64],
    pub len: u8,
}

impl RawFrame {
    pub fn from_slice(src: &[u8]) -> Self {
        let len = src.len().min(64);
        let mut bytes = [0u8; 64];
        bytes[..len].copy_from_slice(&src[..len]);
        Self {
            bytes,
            len: len as u8,
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// Lightweight battery & charging status returned by `read_battery()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryInfo {
    /// True if the mouse is actively reachable (awake & linked to receiver, or plugged in).
    pub online: bool,
    /// Raw firmware battery percentage (0..=100), e.g. CompX `Byte 6`, or `None` when offline.
    pub percent: Option<u8>,
    /// Vendor voltage-curve percentage (e.g. Bibimbap `P(voltage_mv, charging)`), if available.
    pub voltage_percent: Option<u8>,
    /// True if charging on USB power, `None` if unavailable or mouse offline.
    pub charging: Option<bool>,
    /// Cell voltage in millivolts when reported by firmware.
    pub voltage_mv: Option<u16>,
    /// 3-byte device address from CompX `cmd 0x03` (`[frame[9], frame[8], frame[7]]`, Bibimbap `bat_xxxxxx`).
    pub device_addr: Option<[u8; 3]>,
    /// Model name directly included inside the battery packet when available (e.g. Scyrox `0x2E` paired PID),
    /// costing zero extra HID packets.
    pub detected_model: Option<&'static str>,
    /// Raw HID reply packet for the battery command (`cmd 0x04` / `0x2E` / `0x72`).
    pub raw_battery: Option<RawFrame>,
    /// Raw HID reply packet for the online/status pre-check (`cmd 0x03`), if sent.
    pub raw_online: Option<RawFrame>,
}

impl BatteryInfo {
    pub const fn offline(
        device_addr: Option<[u8; 3]>,
        raw_online: Option<RawFrame>,
        raw_battery: Option<RawFrame>,
    ) -> Self {
        Self {
            online: false,
            percent: None,
            voltage_percent: None,
            charging: None,
            voltage_mv: None,
            device_addr,
            detected_model: None,
            raw_battery,
            raw_online,
        }
    }
}

/// Full driver configuration parameters returned by `read_driver_info()`.
/// Any field unsupported by a model/firmware is `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DriverInfo {
    /// Refined model name resolved via CID/MID or receiver paired identity.
    pub detected_model: Option<&'static str>,
    /// Current active DPI (X axis).
    pub active_dpi: Option<u32>,
    /// Current active DPI stage index (1-based).
    pub active_dpi_stage: Option<u8>,
    /// All configured DPI stages (X axis values).
    pub dpi_stages: Option<Vec<u32>>,
    /// Current report / polling rate in Hz (e.g. 125..=8000).
    pub polling_rate_hz: Option<u16>,
    /// Lift-off distance (LOD) in millimetres.
    pub lod_mm: Option<f32>,
    /// Auto-sleep timeout in seconds.
    pub sleep_secs: Option<u16>,
    /// Key debounce time in milliseconds.
    pub debounce_ms: Option<u8>,
    /// Motion Sync enabled flag.
    pub motion_sync: Option<bool>,
    /// Angle Snapping enabled flag.
    pub angle_snapping: Option<bool>,
    /// Ripple Control enabled flag.
    pub ripple_control: Option<bool>,
    /// Active onboard profile index (1-based).
    pub active_profile: Option<u8>,
    /// Mouse firmware version string (e.g. `v3.05`).
    pub mouse_firmware: Option<String>,
    /// Dongle / receiver firmware version string (e.g. `v2.25`).
    pub dongle_firmware: Option<String>,
    /// Refined sensor codec resolved at runtime via CID/MID (or spec default for CompX17).
    pub sensor_kind: Option<SensorKind>,
    /// Hardware maximum polling rate in Hz reported by handshake (`cmd 0x01` byte 12).
    pub max_polling_rate_hz: Option<u16>,
    /// Runtime `(CID, MID)` identity when reported by the device.
    pub cid_mid: Option<(u8, u8)>,
}

/// High-frequency mouse parameter write request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteParam {
    /// Switch active DPI stage (1-based: `1..=stage_count`).
    ActiveDpiStage(u8),
    /// Modify the DPI value of `stage` (1-based) to `dpi` (clamped & step-aligned to hardware).
    DpiStageValue { stage: u8, dpi: u32 },
    /// Set report/polling rate in Hz (`125 | 250 | 500 | 1000 | 2000 | 4000 | 8000`).
    PollingRateHz(u16),
    /// Set lift-off distance in tenths of a millimetre (e.g. `7` = `0.7 mm`, `20` = `2.0 mm`).
    LodTenthsMm(u8),
    /// Set auto-sleep timeout in seconds.
    SleepSecs(u16),
    /// Set key debounce time in milliseconds.
    DebounceMs(u8),
    /// Toggle Motion Sync.
    MotionSync(bool),
    /// Toggle Angle Snapping (linear / straight-line correction).
    AngleSnapping(bool),
    /// Toggle Ripple Control.
    RippleControl(bool),
}

/// Hardware-verified writable capabilities for a connected mouse.
/// Protocols or fields not 100% verified stay read-only (`writable == false`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteCaps {
    pub writable: bool,
    pub dpi_min: u32,
    pub dpi_max: u32,
    /// Step size for the Flyout coarse `-` / `+` buttons (`10` for 1-step/10-step sensors, `50` for 50-step).
    pub dpi_button_step: u32,
    /// Optional fine step size (e.g. `Some(1)` for hardware 1-DPI sensors like Pulsar 3955).
    pub dpi_fine_step: Option<u32>,
    /// Legal polling rates in Hz (filtered by hardware wired/wireless capability).
    pub polling_rates: Vec<u16>,
    /// Legal LOD heights in tenths of mm (e.g. `7..=17` for Pulsar 3955, `[7, 10, 20]` for XS-1/3950).
    pub lod_tenths_mm: Vec<u8>,
    /// Legal auto-sleep timeout presets in seconds.
    pub sleep_secs: Vec<u16>,
    /// Preset debounce values in ms shown as pills, plus hardware upper bound.
    pub debounce_presets_ms: Vec<u8>,
    pub debounce_max_ms: u8,
    pub can_motion_sync: bool,
    pub can_angle_snapping: bool,
    pub can_ripple_control: bool,
}

/// One planned write transaction (exact wire frames ready for `--set-dry-run` inspection or send).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedWrite {
    pub summary: String,
    pub frames: Vec<RawFrame>,
    /// True for operations (like polling-rate changes) that may briefly reset the RF/USB link.
    pub needs_reconnect_delay: bool,
}

/// One captured raw RX frame observed during `--verify-write` diagnostics.
#[derive(Clone, Debug)]
pub struct WriteTraceStep {
    pub tx: RawFrame,
    pub rx_frames: Vec<(u64, RawFrame)>,
    pub ack_matched: bool,
    pub attempts: u8,
}

/// Full diagnostic trace returned by `write_param_with_trace()` (used by `--verify-write`).
#[derive(Clone, Debug)]
pub struct WriteTraceReport {
    pub planned: PlannedWrite,
    pub steps: Vec<WriteTraceStep>,
    pub ack_error: Option<String>,
    pub readback_info: Option<DriverInfo>,
    pub readback_matched: bool,
}

/// Errors returned by protocol queries and writes.
#[derive(Debug, Clone)]
pub enum ProtocolError {
    Hid(HidError),
    InvalidReply(&'static str),
    InvalidParam(&'static str),
    Unsupported(&'static str),
    /// Structured write failure carrying a concise stage tag (`online`, `ack`, `readback`, `mismatch`).
    WriteFailed {
        stage: &'static str,
        detail: &'static str,
    },
}

impl From<HidError> for ProtocolError {
    fn from(err: HidError) -> Self {
        Self::Hid(err)
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hid(e) => write!(f, "{e}"),
            Self::InvalidReply(msg) => write!(f, "invalid protocol reply: {msg}"),
            Self::InvalidParam(msg) => write!(f, "invalid parameter: {msg}"),
            Self::Unsupported(msg) => write!(f, "unsupported operation: {msg}"),
            Self::WriteFailed { stage, detail } => write!(f, "write failed [{stage}]: {detail}"),
        }
    }
}

/// Checks whether a Windows HID collection matches the exact vendor control channel
/// required by `spec.protocol`.
pub fn collection_matches(coll: &HidCollection, spec: &DeviceSpec) -> bool {
    match spec.protocol {
        ProtocolKind::Compx17 => {
            if coll.usage_page != 0xFF02
                || coll.usage != 0x0002
                || coll.input_len != 17
                || coll.output_len != 17
            {
                return false;
            }
            // Pulsar and wireless CompX receivers expose the battery/config channel on MI_01.
            if spec.brand == Brand::Pulsar || spec.connection == ConnectionMode::Wireless {
                coll.interface.is_none_or(|iface| iface == 1)
            } else {
                true
            }
        }
        ProtocolKind::Scyrox64 => {
            coll.usage_page == 0xFF00
                && coll.usage == 0x0002
                && coll.input_len == 64
                && coll.output_len == 64
        }
        ProtocolKind::Nordic54 => {
            coll.usage_page == 0xFF05
                && coll.usage == 0x0001
                && coll.input_len == 64
                && coll.output_len == 64
        }
    }
}

/// Lightweight battery + charging query only. Opens and immediately closes the HID handle.
pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::read_battery(coll, spec),
        ProtocolKind::Scyrox64 => scyrox64::read_battery(coll, spec),
        ProtocolKind::Nordic54 => nordic54::read_battery(coll, spec),
    }
}

/// Full driver-parameter query (DPI, polling rate, LOD, sleep, firmware, etc.).
/// Opens and immediately closes its own HID handle.
pub fn read_driver_info(
    coll: &HidCollection,
    spec: &DeviceSpec,
) -> Result<DriverInfo, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::read_driver_info(coll, spec),
        ProtocolKind::Scyrox64 => scyrox64::read_driver_info(coll, spec),
        ProtocolKind::Nordic54 => nordic54::read_driver_info(coll, spec),
    }
}

/// Aligns `dpi` to the hardware-representable step and `[min, max]` bounds for `protocol` + `sensor`.
pub fn align_dpi_for_device(protocol: ProtocolKind, sensor: SensorKind, dpi: u32) -> u32 {
    match protocol {
        ProtocolKind::Compx17 => compx17::align_dpi(sensor, dpi),
        ProtocolKind::Scyrox64 => scyrox64::align_dpi(dpi),
        ProtocolKind::Nordic54 => nordic54::align_dpi(dpi),
    }
}

/// Steps `current` DPI by signed `delta` (`-10`, `-1`, `+1`, `+10`, `-50`, `+50`) according to
/// the exact hardware step resolution of `protocol` + `sensor`.
pub fn step_dpi_for_device(
    protocol: ProtocolKind,
    sensor: SensorKind,
    current: u32,
    delta: i32,
) -> u32 {
    match protocol {
        ProtocolKind::Compx17 => compx17::step_dpi_by(sensor, current, delta),
        ProtocolKind::Scyrox64 => scyrox64::step_dpi_by(current, delta),
        ProtocolKind::Nordic54 => nordic54::step_dpi_by(current, delta),
    }
}

/// Returns the hardware-verified writable capabilities for `spec` + `info` across all 3 protocols.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::write_capabilities(spec, info),
        ProtocolKind::Scyrox64 => scyrox64::write_capabilities(spec, info),
        ProtocolKind::Nordic54 => nordic54::write_capabilities(spec, info),
    }
}

/// Builds the exact wire frame(s) for `param` without sending anything over HID (`--set-dry-run`).
pub fn plan_write(
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<PlannedWrite, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::plan_write(spec, info, param),
        ProtocolKind::Scyrox64 => scyrox64::plan_write(spec, info, param),
        ProtocolKind::Nordic54 => nordic54::plan_write(spec, info, param),
    }
}

/// Executes a verified hardware write and reads back live `DriverInfo` from the mouse to confirm.
/// Does NOT touch battery smoothing cache.
pub fn write_param_and_readback(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Scyrox64 => scyrox64::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Nordic54 => nordic54::write_param_and_readback(coll, spec, info, param),
    }
}

/// Executes a verified hardware write while recording every TX/RX frame for `--verify-write`.
pub fn write_param_with_trace(
    coll: &HidCollection,
    spec: &DeviceSpec,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Scyrox64 => scyrox64::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Nordic54 => nordic54::write_param_with_trace(coll, spec, info, param),
    }
}
