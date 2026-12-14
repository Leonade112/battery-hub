//! Protocol dispatcher enforcing strict separation between:
//! - `read_battery()`: minimal battery + charging command (for low-power background polling).
//! - `read_driver_info()`: full driver parameters (DPI, polling rate, LOD, sleep, firmware, etc.).
//!
//! Each call opens a short-lived Win32 HID handle and immediately closes it before returning.

pub mod asus_rog;
pub mod compx17;
pub mod endgame_gear;
pub mod finalmouse;
pub mod lamzu;
pub mod logitech;
pub mod mchose;
pub mod ninjutso;
pub mod nordic54;
pub mod rapoo;
pub mod razer;
pub mod scyrox64;
pub mod vaxee;
pub mod wlmouse;
pub mod zowie;

use std::fmt;

use crate::hid::{HidCollection, HidError};
use crate::registry::{Brand, ConnectionMode, DeviceSpec, ProtocolKind, SensorKind};

/// Maximum wire frame length stored in `RawFrame` (covers 91-byte Windows Razer Feature Reports).
pub const RAW_FRAME_MAX_LEN: usize = 96;

/// Fixed-size zero-heap raw HID reply snapshot captured during `read_battery()` / `--set-dry-run`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawFrame {
    pub bytes: [u8; RAW_FRAME_MAX_LEN],
    pub len: u8,
}

impl RawFrame {
    pub fn from_slice(src: &[u8]) -> Self {
        let len = src.len().min(RAW_FRAME_MAX_LEN);
        let mut bytes = [0u8; RAW_FRAME_MAX_LEN];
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

/// Logical device result produced by `poll_endpoint_devices()`.
/// Single-device protocols return 1 slot (`device_index = 0xFF`); multi-slot receivers
/// (such as Logitech Bolt / Unifying / Lightspeed) may return 1..=6 mouse slots.
#[derive(Clone, Debug)]
pub struct PolledSlot {
    pub device_index: u8,
    pub canonical_key: Option<String>,
    pub dynamic_name: Option<String>,
    pub battery: Result<BatteryInfo, ProtocolError>,
    pub driver: Option<(DriverInfo, WriteCaps)>,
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

/// Sensor performance / run mode reported by hardware across supported protocol families.
/// Each device advertises only the exact discrete subset it physically supports in `WriteCaps::sensor_modes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SensorMode {
    /// Low-power / eco mode (e.g. Pulsar `LP` @ `0x00B9 = 0`).
    LowPower,
    /// Standard / baseline mode (ATK Basic `0`, Scyrox Standard `0`, WLmouse Standard `0`).
    Standard,
    /// High-speed / high-performance mode (Pulsar `HP` @ `0x00B9 = 1`, WLmouse High-Speed `0x0B = 1`).
    HighSpeed,
    /// Automatic corded / high-polling sensor mode (Pulsar wired or >1000 Hz, hardware read-only).
    Corded,
    /// Competitive / esports mode (Scyrox Competitive `1`, ATK Shard/Athletics `1`/`4`).
    Competitive,
    /// Extreme / 20,000 FPS integrated sensor tier (ATK Shard MAX `2` / Athletics MAX `5`).
    Extreme,
}

impl SensorMode {
    /// Canonical CLI token used by `--set-dry-run` / `--verify-write` / `--once`.
    pub const fn cli_name(self) -> &'static str {
        match self {
            Self::LowPower => "lp",
            Self::Standard => "standard",
            Self::HighSpeed => "high",
            Self::Corded => "corded",
            Self::Competitive => "competitive",
            Self::Extreme => "extreme",
        }
    }
}

/// Reason a readable `sensor_mode` or `turbo_20k` capability is locked read-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PerfLockReason {
    /// Pulsar automatically forces `Corded` (full-speed) mode while wired, wireless >1000 Hz,
    /// or 20,000 FPS Turbo Mode is enabled.
    AutoCorded {
        wired: bool,
        high_poll: bool,
        turbo_20k: bool,
    },
    /// Sub-model has not been individually write-verified (safe read-only probe).
    UnverifiedModel,
    /// Protocol family is strictly read-only in this release (e.g. WLmouse Gen.1 4K).
    ReadOnlyProtocol,
    /// Firmware did not advertise write support during live capability probing.
    FirmwareUnsupported,
}

/// Fixed-size zero-heap raw byte diagnostic snapshot of performance mode & 20K Turbo registers
/// captured during `read_driver_info()` for `--once --raw`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PerfRawDiag {
    pub mode_tag: &'static str,
    pub mode_bytes: [u8; 8],
    pub mode_len: u8,
    pub turbo_tag: &'static str,
    pub turbo_bytes: [u8; 8],
    pub turbo_len: u8,
}

impl PerfRawDiag {
    pub fn set_mode(&mut self, tag: &'static str, bytes: &[u8]) {
        self.mode_tag = tag;
        let len = bytes.len().min(self.mode_bytes.len());
        self.mode_bytes[..len].copy_from_slice(&bytes[..len]);
        self.mode_len = len as u8;
    }

    pub fn set_turbo(&mut self, tag: &'static str, bytes: &[u8]) {
        self.turbo_tag = tag;
        let len = bytes.len().min(self.turbo_bytes.len());
        self.turbo_bytes[..len].copy_from_slice(&bytes[..len]);
        self.turbo_len = len as u8;
    }

    pub fn mode_slice(&self) -> &[u8] {
        &self.mode_bytes[..usize::from(self.mode_len)]
    }

    pub fn turbo_slice(&self) -> &[u8] {
        &self.turbo_bytes[..usize::from(self.turbo_len)]
    }

    pub const fn is_empty(&self) -> bool {
        self.mode_len == 0 && self.turbo_len == 0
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
    /// Sensor performance / run mode (`LP` / `Standard` / `HighSpeed` / `Corded` / `Competitive` / `Extreme`).
    pub sensor_mode: Option<SensorMode>,
    /// Independent 20,000 FPS Turbo scan-rate mode (`None` when unsupported or integrated into `sensor_mode`).
    pub turbo_20k: Option<bool>,
    /// Raw register byte snapshot for performance mode & 20K Turbo (`--once --raw` diagnostics).
    pub perf_raw: Option<PerfRawDiag>,
    /// Raw Pulsar `0x00B9` LP/HP byte preserved when wired/>1kHz auto-locks `sensor_mode` to `Corded`.
    pub pulsar_sensor_mode_raw: Option<u8>,
    /// True when ATK CompX `0x00B5` matched the verified `[0x06, 0x4F]` marker on live readback.
    pub atk_perf_marker_ok: bool,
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
    /// WLmouse LOD mode byte preserved on `0x01/0x08` writes (`3` standard / `11` precise / `0`).
    pub wlmouse_lod_mode: Option<u8>,
    /// WLmouse `LODMutliGearEnable` capability (`true` on Beast X V2 / Huan M).
    pub wlmouse_lod_multi: Option<bool>,
    /// WLmouse Huan / Huan M `0x01/0x97` temporary DPI mode active -> DPI editing stays read-only.
    pub wlmouse_temp_dpi_lock: bool,
    /// WLmouse `0x01/0x8D` separate X/Y DPI axes active (preserve Y when editing X).
    pub wlmouse_separate_axes: bool,
    /// WLmouse `0x01/0x8C GetDPIMax` reported hardware ceiling (`26000` / `30000` / `50000`).
    pub wlmouse_dpi_max: Option<u32>,
    /// Dynamic model name queried over the wire (e.g. Logitech `0x0005` GetDeviceName).
    pub dynamic_model_name: Option<String>,
    /// MCHOSE `0x12/0x67` live config blob snapshot used for safe read-modify-write `0x57`.
    pub mchose_config_blob: Option<[u8; 64]>,
    /// Razer transaction ID that answered on this device (`0x1F` / `0x3F` / `0xFF`).
    pub razer_tid: Option<u8>,
    /// True when Razer answered extended polling rate (`0x00/0xC0`) rather than legacy (`0x00/0x85`).
    pub razer_polling_extended: bool,
    /// True when Logitech `0x8100` reports Onboard Profile Mode (`0x01`); writes stay locked!
    pub logi_onboard_locked: bool,
    /// True when Logitech mouse uses `0x2202` Extended Adjustable DPI (false = `0x2201`).
    pub logi_dpi_extended: bool,
    /// Logitech DPI bounds & step parsed from `0x2201` / `0x2202` list.
    pub logi_dpi_min: Option<u32>,
    pub logi_dpi_max: Option<u32>,
    pub logi_dpi_step: Option<u32>,
    /// Logitech supported polling rates decoded from `0x8060` / `0x8061`.
    pub logi_report_rates: Vec<u16>,
    /// ASUS ROG OMNI paired mouse PID (resolved from `col01` pair list).
    pub asus_omni_mouse_pid: Option<u16>,
    /// ASUS ROG 4-stage DPI indicator RGB colors preserved on DPI writes (`12 04 03`).
    pub asus_dpi_colors: Option<[[u8; 3]; 4]>,
    /// ASUS ROG power page tail `[warning, battery_type, full_charge_effect]` preserved on sleep writes.
    pub asus_power_tail: Option<[u8; 3]>,
    /// True when Endgame Gear collection matched Gen 1 WE (`FF02:0002`); false for Gen 2 4K (`0xA1`).
    pub egg_is_gen1_we: bool,
    /// VAXEE actual mouse PID (`cmd 0x0A` on receiver, or direct USB PID) gating Gen 1 vs Gen 2.
    pub vaxee_mouse_pid: Option<u16>,
    /// VAXEE performance tracking mode flag (gates >1000 Hz polling writes).
    pub vaxee_perf_mode: Option<bool>,
}

/// High-level read-only banner notice displayed in the Flyout card when a device cannot be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnlyNotice {
    /// Hardware has no software driver / parameter protocol (e.g. BenQ ZOWIE).
    DriverlessHardware,
    /// Device is running in Onboard Memory Mode (e.g. Logitech `0x8100 = 1`); never auto-switch to Host.
    OnboardProfileMode,
    /// Sub-model / firmware lacks 100% write-byte verification and stays safely read-only.
    ReadOnlySubmodel,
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
    /// Set sensor performance / run mode.
    SensorMode(SensorMode),
    /// Toggle independent 20,000 FPS Turbo scan-rate mode.
    Turbo20k(bool),
}

/// Hardware-verified writable capabilities for a connected mouse.
/// Protocols or fields not 100% verified stay read-only (`writable == false`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteCaps {
    pub writable: bool,
    /// Whether DPI stage switching and DPI value editing are allowed (false e.g. under Huan 0x97 temp DPI lock).
    pub can_edit_dpi: bool,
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
    /// Discrete sensor performance modes writable on this exact device (empty = unsupported or read-only).
    pub sensor_modes: Vec<SensorMode>,
    /// Explicit read-only lock reason when `DriverInfo::sensor_mode` is `Some` but not writable.
    pub sensor_mode_lock: Option<PerfLockReason>,
    /// True when `DriverInfo::turbo_20k` is verified writable on this device/firmware.
    pub can_turbo_20k: bool,
    /// Explicit read-only lock reason when `DriverInfo::turbo_20k` is `Some` but not writable.
    pub turbo_20k_lock: Option<PerfLockReason>,
    /// True when enabling 20K Turbo auto-enables a prerequisite performance mode (WLmouse High-Speed, Scyrox CompX Competitive).
    pub turbo_links_perf_mode: bool,
    /// Optional card-level read-only explanation shown in the Flyout when `writable == false`.
    pub readonly_notice: Option<ReadOnlyNotice>,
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
        ProtocolKind::Wlmouse => {
            // Strictly isolate Beast X V2 / Huan / Huan M's 512/513-byte LCD transfer channel:
            // match ONLY `UsagePage 0xFFFF` with Feature Report length in 64..=65 bytes.
            coll.usage_page == 0xFFFF && (64..=65).contains(&coll.feature_len)
        }
        ProtocolKind::Wlmouse4k => {
            coll.usage_page >= 0xFF00 && coll.input_len == 64 && coll.output_len == 64
        }
        ProtocolKind::Lamzu => {
            // LAMZU Aurora (`373E` strict whitelist / `37B0`): CompX Feature Report 0 (`FFFF`, 64..=65B).
            coll.usage_page == 0xFFFF && (64..=65).contains(&coll.feature_len)
        }
        ProtocolKind::Zowie => {
            // DW / U2 (`8008` / `800A`): match the `0xFF03` 16B output channel (sibling `0xFF04` input opened alongside).
            // EC-CW (`8005` / `8006`): match vendor 65B output channel.
            if matches!(spec.pid, 0x8008 | 0x800A) {
                coll.usage_page == 0xFF03 && coll.output_len == 16
            } else {
                (coll.usage_page >= 0xFF00 || coll.usage_page == 0x00FF) && coll.output_len == 65
            }
        }
        ProtocolKind::Mchose => mchose::collection_matches(coll, spec),
        ProtocolKind::Razer => {
            // Match ONLY collections declaring Razer's 91-byte Windows Feature Report (1B ID 0 + 90B body).
            // Never hardcode `MI_00` (newer mice like DeathAdder V4 Pro expose 91B on `MI_03`);
            // anti-fanout deduplication picks strictly 1 interface per physical USB device (`MI_00` preferred).
            coll.feature_len == 91
        }
        ProtocolKind::Logitech => {
            // HID++ over USB (`0xFF00`: Usage 1 = 7B short 0x10, Usage 2 = 20B long 0x11)
            // or Bluetooth (`0xFF43`: 20B long 0x11).
            (coll.usage_page == 0xFF00
                && ((coll.usage == 0x0002 && coll.output_len >= 20 && coll.input_len >= 20)
                    || (coll.usage == 0x0001 && coll.output_len >= 7 && coll.input_len >= 7)))
                || (coll.usage_page == 0xFF43 && coll.output_len >= 20 && coll.input_len >= 20)
        }
        ProtocolKind::Finalmouse => finalmouse::collection_matches(coll, spec),
        ProtocolKind::Rapoo => rapoo::collection_matches(coll, spec),
        ProtocolKind::AsusRog => asus_rog::collection_matches(coll, spec),
        ProtocolKind::EndgameGear => endgame_gear::collection_matches(coll, spec),
        ProtocolKind::Vaxee => vaxee::collection_matches(coll, spec),
        ProtocolKind::Ninjutso => ninjutso::collection_matches(coll, spec),
    }
}

/// Tie-breaking priority when multiple HID collections on the same USB device match `spec`.
/// Lower value wins (`0` preferred over `1`).
pub const fn collection_priority(coll: &HidCollection, spec: &DeviceSpec) -> u8 {
    match spec.protocol {
        ProtocolKind::Wlmouse | ProtocolKind::Lamzu => {
            if coll.usage == 0x0000 {
                0
            } else {
                1
            }
        }
        ProtocolKind::Razer => match coll.interface {
            Some(0) => 0,
            Some(3) => 1,
            _ => 2,
        },
        ProtocolKind::Logitech => {
            if coll.usage_page == 0xFF00 && coll.usage == 0x0002 {
                0
            } else if coll.usage_page == 0xFF00 && coll.usage == 0x0001 {
                1
            } else {
                2
            }
        }
        ProtocolKind::Mchose => {
            if coll.feature_len >= 65 {
                0
            } else {
                1
            }
        }
        ProtocolKind::Rapoo => rapoo::collection_priority(coll),
        ProtocolKind::EndgameGear => endgame_gear::collection_priority(coll),
        _ => 0,
    }
}

/// Deduplication key ensuring each physical USB endpoint is polled at most once even when a device
/// exposes multiple matching collections or interfaces (e.g. Razer `MI_00`+`MI_03`, Logitech `0x0001`+`0x0002`).
pub fn collection_dedup_key(coll: &HidCollection, spec: &DeviceSpec) -> String {
    match spec.protocol {
        // Razer: strictly 1 interface per `(VID, PID)` physical device (ZERO multi-interface fan-out).
        ProtocolKind::Razer => format!("razer:{:04x}:{:04x}", coll.vid, coll.pid),
        // Logitech & ZOWIE: group sibling collections (`col01`/`col02`, `0xFF03`/`0xFF04`) on one physical device.
        ProtocolKind::Logitech => format!(
            "logi:{:04x}:{:04x}:{}",
            coll.vid,
            coll.pid,
            coll.physical_sibling_key()
        ),
        ProtocolKind::Zowie => format!(
            "zowie:{:04x}:{:04x}:{}",
            coll.vid,
            coll.pid,
            coll.physical_sibling_key()
        ),
        ProtocolKind::Rapoo => format!("rapoo:{:04x}:{:04x}", coll.vid, coll.pid),
        ProtocolKind::AsusRog => format!(
            "asus:{:04x}:{:04x}:{}",
            coll.vid,
            coll.pid,
            coll.physical_sibling_key()
        ),
        ProtocolKind::EndgameGear => format!(
            "egg:{:04x}:{:04x}:{}",
            coll.vid,
            coll.pid,
            coll.physical_sibling_key()
        ),
        _ => format!(
            "{:04x}:{:04x}:{}",
            coll.vid,
            coll.pid,
            coll.instance_prefix().to_ascii_lowercase()
        ),
    }
}

/// Polls one matched HID endpoint, returning 1 logical device slot for standard protocols or
/// `1..=6` mouse slots for multi-device Logitech receivers (filtering out keyboards & empty slots).
pub fn poll_endpoint_devices(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    fetch_driver: bool,
) -> Vec<PolledSlot> {
    match spec.protocol {
        ProtocolKind::Logitech => {
            logitech::poll_endpoint_devices(coll, all_colls, spec, fetch_driver)
        }
        ProtocolKind::Rapoo => rapoo::poll_endpoint_devices(coll, all_colls, spec, fetch_driver),
        ProtocolKind::AsusRog => {
            asus_rog::poll_endpoint_devices(coll, all_colls, spec, fetch_driver)
        }
        ProtocolKind::EndgameGear => {
            endgame_gear::poll_endpoint_devices(coll, all_colls, spec, fetch_driver)
        }
        ProtocolKind::Vaxee => vaxee::poll_endpoint_devices(coll, spec, fetch_driver),
        ProtocolKind::Ninjutso => ninjutso::poll_endpoint_devices(coll, spec, fetch_driver),
        ProtocolKind::Finalmouse => {
            let battery = finalmouse::read_battery(coll, spec);
            let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
                finalmouse::read_driver_info(coll, spec).ok().map(|info| {
                    let caps = finalmouse::write_capabilities(spec, &info);
                    (info, caps)
                })
            } else {
                None
            };
            vec![PolledSlot {
                device_index: 0xFF,
                canonical_key: Some(finalmouse::canonical_key_for_pid(spec.pid)),
                dynamic_name: None,
                battery,
                driver,
            }]
        }
        ProtocolKind::Zowie => {
            let battery = zowie::read_battery(coll, all_colls, spec);
            let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
                let info = DriverInfo::default();
                let caps = zowie::write_capabilities(spec, &info);
                Some((info, caps))
            } else {
                None
            };
            vec![PolledSlot {
                device_index: 0xFF,
                canonical_key: None,
                dynamic_name: None,
                battery,
                driver,
            }]
        }
        _ => {
            let battery = read_battery(coll, spec);
            let driver = if fetch_driver && matches!(battery, Ok(ref b) if b.online) {
                read_driver_info(coll, spec).ok().map(|info| {
                    let caps = write_capabilities(spec, &info);
                    (info, caps)
                })
            } else {
                None
            };
            let dynamic_name = driver
                .as_ref()
                .and_then(|(d, _)| d.dynamic_model_name.clone());
            vec![PolledSlot {
                device_index: 0xFF,
                canonical_key: None,
                dynamic_name,
                battery,
                driver,
            }]
        }
    }
}

/// Lightweight battery + charging query only. Opens and immediately closes the HID handle.
pub fn read_battery(coll: &HidCollection, spec: &DeviceSpec) -> Result<BatteryInfo, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::read_battery(coll, spec),
        ProtocolKind::Scyrox64 => scyrox64::read_battery(coll, spec),
        ProtocolKind::Nordic54 => nordic54::read_battery(coll, spec),
        ProtocolKind::Wlmouse => wlmouse::read_battery(coll, spec),
        ProtocolKind::Wlmouse4k => wlmouse::read_battery_4k(coll, spec),
        ProtocolKind::Lamzu => lamzu::read_battery(coll, spec),
        ProtocolKind::Zowie => zowie::read_battery(coll, &[], spec),
        ProtocolKind::Mchose => mchose::read_battery(coll, spec),
        ProtocolKind::Razer => razer::read_battery(coll, spec),
        ProtocolKind::Logitech => Err(ProtocolError::Unsupported(
            "use poll_endpoint_devices for Logitech HID++",
        )),
        ProtocolKind::Finalmouse => finalmouse::read_battery(coll, spec),
        ProtocolKind::Rapoo => rapoo::read_battery(coll, spec),
        ProtocolKind::AsusRog => asus_rog::read_battery(coll, spec),
        ProtocolKind::EndgameGear => endgame_gear::read_battery(coll, spec),
        ProtocolKind::Vaxee => vaxee::read_battery(coll, spec),
        ProtocolKind::Ninjutso => ninjutso::read_battery(coll, spec),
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
        ProtocolKind::Wlmouse => wlmouse::read_driver_info(coll, spec),
        ProtocolKind::Wlmouse4k => wlmouse::read_driver_info_4k(coll, spec),
        ProtocolKind::Lamzu => lamzu::read_driver_info(coll, spec),
        ProtocolKind::Zowie => Ok(DriverInfo::default()),
        ProtocolKind::Mchose => mchose::read_driver_info(coll, spec),
        ProtocolKind::Razer => razer::read_driver_info(coll, spec),
        ProtocolKind::Logitech => Err(ProtocolError::Unsupported(
            "use poll_endpoint_devices for Logitech HID++",
        )),
        ProtocolKind::Finalmouse => finalmouse::read_driver_info(coll, spec),
        ProtocolKind::Rapoo => rapoo::read_driver_info(coll, spec),
        ProtocolKind::AsusRog => asus_rog::read_driver_info(coll, spec),
        ProtocolKind::EndgameGear => endgame_gear::read_driver_info(coll, spec),
        ProtocolKind::Vaxee => vaxee::read_driver_info(coll, spec),
        ProtocolKind::Ninjutso => Ok(DriverInfo::default()),
    }
}

/// Aligns `dpi` to the hardware-representable step and `[min, max]` bounds for `protocol` + `sensor`.
pub fn align_dpi_for_device(protocol: ProtocolKind, sensor: SensorKind, dpi: u32) -> u32 {
    match protocol {
        ProtocolKind::Compx17 => compx17::align_dpi(sensor, dpi),
        ProtocolKind::Scyrox64 => scyrox64::align_dpi(dpi),
        ProtocolKind::Nordic54 => nordic54::align_dpi(dpi),
        ProtocolKind::Wlmouse | ProtocolKind::Wlmouse4k => wlmouse::align_dpi(sensor, dpi),
        ProtocolKind::Lamzu => lamzu::align_dpi(dpi),
        ProtocolKind::Zowie => dpi,
        ProtocolKind::Mchose => mchose::align_dpi(dpi),
        ProtocolKind::Razer => razer::align_dpi(dpi),
        ProtocolKind::Logitech => logitech::align_dpi(dpi),
        ProtocolKind::Finalmouse => finalmouse::align_dpi(dpi),
        ProtocolKind::Rapoo | ProtocolKind::Ninjutso => dpi,
        ProtocolKind::AsusRog => asus_rog::align_dpi(dpi),
        ProtocolKind::EndgameGear => endgame_gear::align_dpi(dpi),
        ProtocolKind::Vaxee => vaxee::align_dpi(dpi),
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
        ProtocolKind::Wlmouse | ProtocolKind::Wlmouse4k => {
            wlmouse::step_dpi_by(sensor, current, delta)
        }
        ProtocolKind::Lamzu => lamzu::step_dpi_by(current, delta),
        ProtocolKind::Zowie => current,
        ProtocolKind::Mchose => mchose::step_dpi_by(current, delta),
        ProtocolKind::Razer => razer::step_dpi_by(current, delta),
        ProtocolKind::Logitech => logitech::step_dpi_by(current, delta),
        ProtocolKind::Finalmouse => finalmouse::step_dpi_by(current, delta),
        ProtocolKind::Rapoo | ProtocolKind::Ninjutso => current,
        ProtocolKind::AsusRog => asus_rog::step_dpi_by(current, delta),
        ProtocolKind::EndgameGear => endgame_gear::step_dpi_by(current, delta),
        ProtocolKind::Vaxee => vaxee::step_dpi_by(current, delta),
    }
}

/// Returns the hardware-verified writable capabilities for `spec` + `info` across all protocols.
pub fn write_capabilities(spec: &DeviceSpec, info: &DriverInfo) -> WriteCaps {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::write_capabilities(spec, info),
        ProtocolKind::Scyrox64 => scyrox64::write_capabilities(spec, info),
        ProtocolKind::Nordic54 => nordic54::write_capabilities(spec, info),
        ProtocolKind::Wlmouse => wlmouse::write_capabilities(spec, info),
        ProtocolKind::Wlmouse4k => WriteCaps {
            sensor_mode_lock: info.sensor_mode.map(|_| PerfLockReason::ReadOnlyProtocol),
            readonly_notice: Some(ReadOnlyNotice::ReadOnlySubmodel),
            ..WriteCaps::default()
        },
        ProtocolKind::Lamzu => lamzu::write_capabilities(spec, info),
        ProtocolKind::Zowie => zowie::write_capabilities(spec, info),
        ProtocolKind::Mchose => mchose::write_capabilities(spec, info),
        ProtocolKind::Razer => razer::write_capabilities(spec, info),
        ProtocolKind::Logitech => logitech::write_capabilities(spec, info),
        ProtocolKind::Finalmouse => finalmouse::write_capabilities(spec, info),
        ProtocolKind::Rapoo => rapoo::write_capabilities(spec, info),
        ProtocolKind::AsusRog => asus_rog::write_capabilities(spec, info),
        ProtocolKind::EndgameGear => endgame_gear::write_capabilities(spec, info),
        ProtocolKind::Vaxee => vaxee::write_capabilities(spec, info),
        ProtocolKind::Ninjutso => ninjutso::write_capabilities(spec, info),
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
        ProtocolKind::Wlmouse => wlmouse::plan_write(spec, info, param),
        ProtocolKind::Wlmouse4k => Err(ProtocolError::Unsupported(
            "WLmouse Beast X 4K is read-only in this release",
        )),
        ProtocolKind::Lamzu => lamzu::plan_write(spec, info, param),
        ProtocolKind::Zowie => Err(ProtocolError::Unsupported(
            "BenQ ZOWIE hardware is driverless and read-only",
        )),
        ProtocolKind::Mchose => mchose::plan_write(spec, info, param),
        ProtocolKind::Razer => razer::plan_write(spec, info, param),
        ProtocolKind::Logitech => logitech::plan_write(spec, info, param),
        ProtocolKind::Finalmouse => finalmouse::plan_write(spec, info, param),
        ProtocolKind::Rapoo => Err(ProtocolError::Unsupported(
            "Rapoo devices are read-only in this release",
        )),
        ProtocolKind::AsusRog => asus_rog::plan_write(spec, info, param),
        ProtocolKind::EndgameGear => endgame_gear::plan_write(spec, info, param),
        ProtocolKind::Vaxee => vaxee::plan_write(spec, info, param),
        ProtocolKind::Ninjutso => Err(ProtocolError::Unsupported(
            "Ninjutso devices are read-only in this release",
        )),
    }
}

/// Executes a verified hardware write and reads back live `DriverInfo` from the mouse to confirm.
/// `device_index` is `0xFF` for direct endpoints or `1..=6` for Logitech receiver slots.
/// Does NOT touch battery smoothing cache.
pub fn write_param_and_readback_slot(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    device_index: u8,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<DriverInfo, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Scyrox64 => scyrox64::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Nordic54 => nordic54::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Wlmouse => wlmouse::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Wlmouse4k => Err(ProtocolError::Unsupported(
            "WLmouse Beast X 4K is read-only in this release",
        )),
        ProtocolKind::Lamzu => lamzu::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Zowie => Err(ProtocolError::Unsupported(
            "BenQ ZOWIE hardware is driverless and read-only",
        )),
        ProtocolKind::Mchose => mchose::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Razer => razer::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Logitech => logitech::write_param_and_readback_slot(
            coll,
            all_colls,
            spec,
            device_index,
            info,
            param,
        ),
        ProtocolKind::Finalmouse => finalmouse::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Rapoo => Err(ProtocolError::Unsupported(
            "Rapoo devices are read-only in this release",
        )),
        ProtocolKind::AsusRog => {
            asus_rog::write_param_and_readback(coll, all_colls, spec, info, param)
        }
        ProtocolKind::EndgameGear => {
            endgame_gear::write_param_and_readback(coll, all_colls, spec, info, param)
        }
        ProtocolKind::Vaxee => vaxee::write_param_and_readback(coll, spec, info, param),
        ProtocolKind::Ninjutso => Err(ProtocolError::Unsupported(
            "Ninjutso devices are read-only in this release",
        )),
    }
}

/// Executes a verified hardware write while recording every TX/RX frame for `--verify-write`.
pub fn write_param_with_trace_slot(
    coll: &HidCollection,
    all_colls: &[HidCollection],
    spec: &DeviceSpec,
    device_index: u8,
    info: &DriverInfo,
    param: WriteParam,
) -> Result<WriteTraceReport, ProtocolError> {
    match spec.protocol {
        ProtocolKind::Compx17 => compx17::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Scyrox64 => scyrox64::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Nordic54 => nordic54::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Wlmouse => wlmouse::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Wlmouse4k => Err(ProtocolError::Unsupported(
            "WLmouse Beast X 4K is read-only in this release",
        )),
        ProtocolKind::Lamzu => lamzu::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Zowie => Err(ProtocolError::Unsupported(
            "BenQ ZOWIE hardware is driverless and read-only",
        )),
        ProtocolKind::Mchose => mchose::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Razer => razer::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Logitech => {
            logitech::write_param_with_trace_slot(coll, all_colls, spec, device_index, info, param)
        }
        ProtocolKind::Finalmouse => finalmouse::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Rapoo => Err(ProtocolError::Unsupported(
            "Rapoo devices are read-only in this release",
        )),
        ProtocolKind::AsusRog => {
            asus_rog::write_param_with_trace(coll, all_colls, spec, info, param)
        }
        ProtocolKind::EndgameGear => {
            endgame_gear::write_param_with_trace(coll, all_colls, spec, info, param)
        }
        ProtocolKind::Vaxee => vaxee::write_param_with_trace(coll, spec, info, param),
        ProtocolKind::Ninjutso => Err(ProtocolError::Unsupported(
            "Ninjutso devices are read-only in this release",
        )),
    }
}
