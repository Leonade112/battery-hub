//! Zero-heap compile-time device registry and CID/MID model resolvers.
//!
//! All VID/PID mappings, protocol selections, and CID/MID model lookups live in
//! static `const` tables and `match` statements (`.rdata` / `.text`), incurring
//! zero runtime heap allocation and zero JSON/HashMap overhead regardless of catalog size.

/// Known vendor IDs monitored in `--probe` and device matching.
pub const VID_PULSAR: u16 = 0x3710;
pub const VID_SCYROX_V2: u16 = 0x395A;
pub const VID_ATK: u16 = 0x373B;
pub const VID_COMPX: u16 = 0x3554;

/// Physical transport mode of a specific USB PID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionMode {
    Wireless,
    Wired,
}

impl ConnectionMode {
    pub const fn label(self, lang: crate::i18n::Lang) -> &'static str {
        let tr = crate::i18n::strings(lang);
        match self {
            Self::Wireless => tr.conn_wireless,
            Self::Wired => tr.conn_wired,
        }
    }
}

/// Brand grouping used to disambiguate shared CompX CID/MID namespaces and register nuances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    Pulsar,
    Scyrox,
    Atk,
}

/// Wire protocol family spoken by a device's vendor HID collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolKind {
    /// CompX / Nordic 52833/52840 17-byte Report 0x08 (`FF02:0002`, `0x55` checksum).
    /// Used by Pulsar Bibimbap (`cMouse`), ATK F1 V2, and Scyrox `3554` revision.
    Compx17,
    /// Scyrox S-Center 2.0 64-byte Report 0x08 (`FF00:0002`, additive checksum at byte 63).
    /// Used by Scyrox V8s / V6s (`VID 0x395A`) and V12M.
    Scyrox64,
    /// CompX / Nordic nRF54L15 64-byte Report 0x08 (`FF05:0001`, command `0x72`).
    /// Used by ATK Zero and newer nRF54L15 BITMOUSE devices.
    Nordic54,
}

/// Sensor DPI and LOD encoding profile for CompX 17-byte flash layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SensorKind {
    /// Pulsar XS-1 (`x1`): 4B DPI at `0x000C` (10..32000), LOD codes `3=0.7, 1=1.0, 2=2.0 mm`.
    PulsarX1,
    /// Pulsar XS-2 (`3955`): 6B LE DPI at `0x1B00` (50..42000), LOD `(code+6)/10 mm` (`1..=11`).
    Pulsar3955,
    /// Pulsar 3950 (`3950`): 4B 50-step DPI at `0x000C`, LOD `3=0.7, 1=1.0, 2=2.0 mm`.
    Pulsar3950,
    /// Scyrox V8s/V6s (`3554` + 3955): 6B LE DPI at `0x1B00`, LOD `1..=5 => 0.7/0.9/1.2/1.4/1.6 mm`.
    Scyrox3955,
    /// Scyrox legacy V8/V6 (`3554` + 3950): 4B 50-step DPI at `0x000C`, LOD `3=0.7, 1=1.0, 2=2.0 mm`.
    Scyrox3950,
    /// ATK PAW3950Ultra (F1 V2 Ultimate/Extreme/Leviatan): 4B DPI at `0x000C` (10..42000), LOD `(code+6)/10 mm`.
    AtkUltra,
    /// ATK PAW3395 / PAW3395Ultra (step 50): 4B DPI at `0x000C` (100..30000), LOD `(code+6)/10 mm`.
    AtkStep50,
    /// ATK PAW3955Master (F1 Ultimate 2.0+ / F1 V3+): 6B LE DPI at `0x1B00` (50..40000), LOD `(code+6)/10 mm`.
    AtkPaw3955Master,
    /// Protocol does not use CompX flash sensor tables (e.g. Scyrox64 / Nordic54).
    Native,
}

/// One static whitelist entry mapping `(VID, PID)` to its model metadata and protocol.
#[derive(Clone, Copy, Debug)]
pub struct DeviceSpec {
    pub vid: u16,
    pub pid: u16,
    pub default_name: &'static str,
    pub brand: Brand,
    pub connection: ConnectionMode,
    pub protocol: ProtocolKind,
    pub default_sensor: SensorKind,
}

const fn entry(
    vid: u16,
    pid: u16,
    default_name: &'static str,
    brand: Brand,
    connection: ConnectionMode,
    protocol: ProtocolKind,
    default_sensor: SensorKind,
) -> DeviceSpec {
    DeviceSpec {
        vid,
        pid,
        default_name,
        brand,
        connection,
        protocol,
        default_sensor,
    }
}

/// Compile-time static whitelist of supported wireless mice and receivers (including wired charging PIDs).
/// Generic wired mice and keyboards are absent and therefore naturally ignored.
pub const KNOWN_DEVICES: &[DeviceSpec] = &[
    // =========================================================================
    // 1 & 2. Pulsar Bibimbap (`cMouse` v1.3.14, VID 0x3710, CompX 17B Report 0x08)
    // Shared receivers resolve exact model & sensor (XS-1 vs XS-2/3955) via CID/MID.
    // =========================================================================
    entry(
        VID_PULSAR,
        0x5406,
        "Pulsar 8K Dongle Gen.2",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x5407,
        "Pulsar 8K Wireless Dongle",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x5501,
        "Pulsar Link 8K Dongle",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x5502,
        "Pulsar Wireless Dongle",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x5503,
        "Pulsar Wireless Dongle",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x5504,
        "Pulsar Link 8K Dongle (5504)",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x5601,
        "Pulsar LINK 2 8K Dongle",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x5603,
        "Pulsar LINK 2 8K Dongle",
        Brand::Pulsar,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    // Pulsar wired charging / direct USB modes (from bbb.pulsar.gg/cMouse/cfg.json)
    entry(
        VID_PULSAR,
        0x3414,
        "Pulsar X2 CrazyLight",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3415,
        "Pulsar TenZ",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3509,
        "Pulsar X2H CrazyLight Mini",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3528,
        "Pulsar X2H CrazyLight Medium",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3506,
        "Pulsar Xlite CrazyLight Mini",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3507,
        "Pulsar X3 CrazyLight Mini",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3508,
        "Pulsar X3 LHD CrazyLight Mini",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3510,
        "Pulsar X2N CrazyLight Mini",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3524,
        "Pulsar X2 CrazyLight Medium",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3525,
        "Pulsar Xlite CrazyLight Medium",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3527,
        "Pulsar X3 LHD CrazyLight Medium",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    entry(
        VID_PULSAR,
        0x3529,
        "Pulsar X2N CrazyLight Medium",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::PulsarX1,
    ),
    // Pulsar 2025/2026 wired PIDs (TenZ 2.0 / CrazyLight 2 / Pro Series — exact model refined via CID/MID)
    entry(
        VID_PULSAR,
        0x3601,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3603,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3604,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3605,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3606,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3607,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3608,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3609,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3610,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3611,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3612,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3613,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3614,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3615,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3618,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x3619,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x7507,
        "Pulsar Feinmann F01 Noctua",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x7601,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x7602,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x7603,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x7604,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x7605,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x9502,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x9503,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    entry(
        VID_PULSAR,
        0x9601,
        "Pulsar cMouse (Wired)",
        Brand::Pulsar,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Pulsar3955,
    ),
    // =========================================================================
    // 3 & 4. Scyrox V8s / V6s — Revision A: S-Center 2.0 64-byte (`VID 0x395A`)
    // =========================================================================
    entry(
        VID_SCYROX_V2,
        0x000E,
        "Scyrox V6s / V8s (Turbo 8K Dongle)",
        Brand::Scyrox,
        ConnectionMode::Wireless,
        ProtocolKind::Scyrox64,
        SensorKind::Native,
    ),
    entry(
        VID_SCYROX_V2,
        0x000C,
        "Scyrox V6s / V8s (Wireless Receiver)",
        Brand::Scyrox,
        ConnectionMode::Wireless,
        ProtocolKind::Scyrox64,
        SensorKind::Native,
    ),
    entry(
        VID_SCYROX_V2,
        0x000B,
        "Scyrox V6s",
        Brand::Scyrox,
        ConnectionMode::Wired,
        ProtocolKind::Scyrox64,
        SensorKind::Native,
    ),
    entry(
        VID_SCYROX_V2,
        0x000D,
        "Scyrox V8s",
        Brand::Scyrox,
        ConnectionMode::Wired,
        ProtocolKind::Scyrox64,
        SensorKind::Native,
    ),
    entry(
        VID_SCYROX_V2,
        0x0006,
        "Scyrox V12M",
        Brand::Scyrox,
        ConnectionMode::Wireless,
        ProtocolKind::Scyrox64,
        SensorKind::Native,
    ),
    // =========================================================================
    // 3 & 4. Scyrox V8s / V6s — Revision B: CompX 17-byte (`VID 0x3554`) + Legacy V8/V6
    // =========================================================================
    entry(
        VID_COMPX,
        0xF517,
        "Scyrox V8s / V6s (Turbo 8K Dongle)",
        Brand::Scyrox,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Scyrox3955,
    ),
    entry(
        VID_COMPX,
        0xF515,
        "Scyrox V8s",
        Brand::Scyrox,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Scyrox3955,
    ),
    entry(
        VID_COMPX,
        0xF5F7,
        "Scyrox V8 / V6 (8K Dongle)",
        Brand::Scyrox,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Scyrox3950,
    ),
    entry(
        VID_COMPX,
        0xF5F6,
        "Scyrox V8 / V6",
        Brand::Scyrox,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Scyrox3950,
    ),
    // =========================================================================
    // 5. ATK F1 V2 (`VID 0x373B`, CompX 17B Report 0x08 + Nordic 54L15 64B ready)
    // =========================================================================
    entry(
        VID_ATK,
        0x11D9,
        "ATK F1 V2 / A9 Ultimate (8K Dongle-L)",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x1031,
        "ATK F1 Ultimate (8K Dongle)",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x11FE,
        "ATK 8K Nano Dongle-L",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x1278,
        "ATK 8K Dongle-L",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x111A,
        "ATK 8K Dongle",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x101B,
        "ATK 8K Dongle",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    // ATK F1 V2 wired modes (verified against OpenMouse ATK HUB catalog)
    entry(
        VID_ATK,
        0x11E3,
        "ATK F1 Extreme 2.0",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x11E4,
        "ATK F1 Ultimate 2.0",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x11ED,
        "ATK F1 Ultra Max 2.0",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkStep50,
    ),
    entry(
        VID_ATK,
        0x126E,
        "ATK F1 Ultra Max 2.0",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x11F0,
        "ATK F1 Leviatan 2.0",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x129C,
        "ATK F1 Ultimate 2.0+",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkPaw3955Master,
    ),
    entry(
        VID_ATK,
        0x11AB,
        "ATK Dragonfly F1 V2 Pro Max",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkStep50,
    ),
    entry(
        VID_ATK,
        0x102E,
        "ATK F1 Ultimate",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    entry(
        VID_ATK,
        0x11B6,
        "ATK A9 Ultimate",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::AtkUltra,
    ),
    // ATK Nordic nRF54L15 64-byte Bitmouse (`FF05:0001`, cmd `0x72`)
    entry(
        VID_ATK,
        0x1154,
        "ATK Zero",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    entry(
        VID_ATK,
        0x1155,
        "ATK Zero (8K Dongle-L1)",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    entry(
        VID_ATK,
        0x124F,
        "ATK Zero (8K Dongle-L0)",
        Brand::Atk,
        ConnectionMode::Wireless,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    entry(
        VID_ATK,
        0x1304,
        "ATK F1 V3 Ultimate+",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    entry(
        VID_ATK,
        0x1307,
        "ATK F1 V3 Ultra Max",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    entry(
        VID_ATK,
        0x1308,
        "ATK F1 V3 Ultimate+",
        Brand::Atk,
        ConnectionMode::Wired,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
];

/// Looks up a static device descriptor by `(VID, PID)` with zero heap allocation.
pub const fn lookup_device(vid: u16, pid: u16) -> Option<&'static DeviceSpec> {
    let mut i = 0;
    while i < KNOWN_DEVICES.len() {
        if KNOWN_DEVICES[i].vid == vid && KNOWN_DEVICES[i].pid == pid {
            return Some(&KNOWN_DEVICES[i]);
        }
        i += 1;
    }
    None
}

/// Returns true if `vid` belongs to one of the target wireless mouse vendors (useful in `--probe`).
pub const fn is_known_mouse_vendor(vid: u16) -> bool {
    matches!(vid, VID_PULSAR | VID_SCYROX_V2 | VID_ATK | VID_COMPX)
}

/// Refines a CompX 17-byte device's model name and sensor codec using runtime `(CID, MID)`
/// returned by `cmd 0x10` (ReadCIDMID) or `cmd 0x01` (Handshake).
pub const fn refine_compx_identity(
    brand: Brand,
    cid: u8,
    mid: u8,
) -> Option<(&'static str, SensorKind)> {
    match brand {
        Brand::Pulsar => lookup_pulsar_cid_mid(cid, mid),
        Brand::Atk => lookup_atk_cid_mid(cid, mid),
        Brand::Scyrox => lookup_scyrox_compx_cid_mid(cid, mid),
    }
}

/// Pulsar Bibimbap (`cMouse`, CID = 87 / `0x57`) static MID lookup table.
/// Verified against `https://bbb.pulsar.gg/cMouse/devicename.json` and `cfg.json`.
pub const fn lookup_pulsar_cid_mid(cid: u8, mid: u8) -> Option<(&'static str, SensorKind)> {
    if cid != 87 {
        return None;
    }
    match mid {
        // TenZ 2.0 (XS-2 / 3955 sensor, up to 42,000 DPI)
        107 => Some(("Pulsar TenZ 2.0 Mini Misty Blue", SensorKind::Pulsar3955)),
        110 => Some((
            "Pulsar TenZ Signature Edition 2.0 Mini",
            SensorKind::Pulsar3955,
        )),
        122 => Some((
            "Pulsar TenZ Signature Edition 2.0 Medium",
            SensorKind::Pulsar3955,
        )),
        123 => Some(("Pulsar TenZ 2.0 Medium Misty Blue", SensorKind::Pulsar3955)),

        // TenZ Gen.1 (XS-1)
        7 | 40 => Some(("Pulsar TenZ Signature Edition", SensorKind::PulsarX1)),
        8 => Some(("Pulsar TenZ", SensorKind::PulsarX1)),
        37 => Some(("Pulsar TenZ Signature RED", SensorKind::PulsarX1)),

        // X2H CrazyLight (XS-1)
        23 | 24 => Some(("Pulsar X2H CrazyLight Mini", SensorKind::PulsarX1)),
        29 | 76 => Some(("Pulsar X2H CrazyLight Medium", SensorKind::PulsarX1)),
        97 => Some((
            "Pulsar X2H CrazyLight Mini (BadSeedTech)",
            SensorKind::PulsarX1,
        )),
        98 => Some((
            "Pulsar X2H CrazyLight Medium (BadSeedTech)",
            SensorKind::PulsarX1,
        )),
        117 => Some(("Pulsar X2H CrazyLight Mini (Volcano)", SensorKind::PulsarX1)),
        119 => Some((
            "Pulsar X2H CrazyLight Medium (Volcano)",
            SensorKind::PulsarX1,
        )),

        // X2 CrazyLight Gen.1 & Gen.2
        1..=6 | 9 | 10 | 12..=16 | 43 | 44 | 82 | 85 | 86 | 95 | 96 | 130..=132 => {
            Some(("Pulsar X2 CrazyLight Mini", SensorKind::PulsarX1))
        }
        27 | 70 | 79..=81 | 83 | 84 | 87..=90 | 109 => {
            Some(("Pulsar X2 CrazyLight Medium", SensorKind::PulsarX1))
        }
        41 => Some(("Pulsar X2 CrazyLight 5th Anniversary", SensorKind::PulsarX1)),
        42 => Some((
            "Pulsar X2 CrazyLight WildScape Desert",
            SensorKind::PulsarX1,
        )),
        139 | 146 => Some(("Pulsar X2 CrazyLight 2 Mini", SensorKind::Pulsar3955)),
        140 | 147 => Some(("Pulsar X2 CrazyLight 2 Medium", SensorKind::Pulsar3955)),

        // Other CrazyLight & XS-2 / 3955 models
        17 | 18 | 116 => Some(("Pulsar Xlite CrazyLight Mini", SensorKind::PulsarX1)),
        34 | 71 | 118 => Some(("Pulsar Xlite CrazyLight Medium", SensorKind::PulsarX1)),
        19 | 20 | 102 => Some(("Pulsar X3 CrazyLight Mini", SensorKind::PulsarX1)),
        72 | 73 | 103 => Some(("Pulsar X3 CrazyLight Medium", SensorKind::PulsarX1)),
        21 | 22 => Some(("Pulsar X3 LHD CrazyLight Mini", SensorKind::PulsarX1)),
        74 | 75 | 104 => Some(("Pulsar X3 LHD CrazyLight Medium", SensorKind::PulsarX1)),
        25 | 26 | 105 => Some(("Pulsar X2N CrazyLight Mini", SensorKind::PulsarX1)),
        77 | 78 | 106 => Some(("Pulsar X2N CrazyLight Medium", SensorKind::PulsarX1)),
        137 => Some(("Pulsar X2N CrazyLight 2 Mini", SensorKind::Pulsar3955)),
        138 | 150 | 151 => Some(("Pulsar X2N CrazyLight 2 Medium", SensorKind::Pulsar3955)),
        101 => Some(("Pulsar Feinmann F01 Noctua Edition", SensorKind::Pulsar3955)),
        108 => Some(("Pulsar LA-2 CrazyLight", SensorKind::Pulsar3955)),
        112 | 120 | 124 | 125 => Some(("Pulsar Susanto-X 2.0", SensorKind::Pulsar3955)),
        126 => Some(("Pulsar X2F CrazyLight", SensorKind::Pulsar3955)),
        133..=136 => Some((
            "Pulsar ZywOo The Chosen Mouse Gen.3",
            SensorKind::Pulsar3955,
        )),
        // Additional verified 2026 XS-2 / 3955 MIDs from official `bbb.pulsar.gg/cMouse/cfg.json`
        111 | 113..=115 | 121 | 141..=145 | 148..=149 | 152..=160 => {
            Some(("Pulsar XS-2 Series", SensorKind::Pulsar3955))
        }
        68 | 69 | 100 => Some((
            "Pulsar ZywOo The Chosen Mouse Gen.2",
            SensorKind::Pulsar3950,
        )),
        91 | 127..=129 => Some(("Pulsar eS FS-1", SensorKind::Pulsar3950)),
        _ => None,
    }
}

/// ATK HUB (`VID 0x373B`) static `(CID, MID)` model lookup table.
/// Verified against OpenMouse `device-catalog.generated.ts` and `atk-hub-3.2.28-identities.tsv`.
pub const fn lookup_atk_cid_mid(cid: u8, mid: u8) -> Option<(&'static str, SensorKind)> {
    match (cid, mid) {
        // ATK F1 V2 (2.0) family
        (1, 7) => Some(("ATK F1 Extreme 2.0", SensorKind::AtkUltra)),
        (1, 8) => Some(("ATK F1 Ultimate 2.0", SensorKind::AtkUltra)),
        (1, 12) => Some(("ATK F1 Ultra Max 2.0", SensorKind::AtkStep50)),
        (1, 13) => Some(("ATK F1 Leviatan 2.0", SensorKind::AtkUltra)),
        (1, 33) => Some(("ATK F1 Ultra Max 2.0", SensorKind::AtkUltra)),
        (1, 59) => Some(("ATK F1 Ultimate 2.0+", SensorKind::AtkPaw3955Master)),

        // ATK F1 V3+ & A9 Ultimate sharing the 11D9 / 1278 8K receiver
        (1, 3) => Some(("ATK A9 Ultimate", SensorKind::AtkUltra)),
        (1, 58) => Some(("ATK F1 V3 Extreme+", SensorKind::AtkPaw3955Master)),
        (1, 60) => Some(("ATK F1 V3 Leviatan+", SensorKind::AtkPaw3955Master)),
        (1, 62..=64) => Some(("ATK F1 V3 Ultimate+", SensorKind::AtkPaw3955Master)),
        (1, 85) => Some(("ATK F1 V3 Ultimate", SensorKind::AtkUltra)),

        // ATK F1 V1 & Dragonfly F1 V2 Pro Max
        (2, 36) => Some(("ATK F1 Pro", SensorKind::AtkStep50)),
        (2, 37) => Some(("ATK F1 Pro Max", SensorKind::AtkStep50)),
        (2, 42) => Some(("ATK F1 Ultimate", SensorKind::AtkUltra)),
        (2, 45) => Some(("ATK F1 Ultra", SensorKind::AtkUltra)),
        (2, 50) => Some(("ATK F1 Extreme", SensorKind::AtkUltra)),
        (2, 56) => Some(("ATK F1 Leviatan", SensorKind::AtkUltra)),
        (2, 110) => Some(("ATK Dragonfly F1 V2 Pro Max", SensorKind::AtkStep50)),
        _ => None,
    }
}

/// Scyrox CompX (`VID 0x3554`, CID = `0x3E`) static MID lookup table.
pub const fn lookup_scyrox_compx_cid_mid(cid: u8, mid: u8) -> Option<(&'static str, SensorKind)> {
    if cid != 0x3E {
        return None;
    }
    match mid {
        5 => Some(("Scyrox V8s", SensorKind::Scyrox3955)),
        1 | 10 | 11 => Some(("Scyrox V8", SensorKind::Scyrox3950)),
        2 | 12 | 13 => Some(("Scyrox V6", SensorKind::Scyrox3950)),
        _ => None,
    }
}

/// Scyrox S-Center 2.0 (`VID 0x395A`) paired mouse VID/PID returned in `0x2E` bytes `[12..16]`.
pub const fn lookup_scyrox_v2_paired(vid: u16, pid: u16) -> Option<&'static str> {
    if vid != VID_SCYROX_V2 {
        return None;
    }
    match pid {
        0x000B => Some("Scyrox V6s"),
        0x000D => Some("Scyrox V8s"),
        0x0003 => Some("Scyrox V12L"),
        0x0005 => Some("Scyrox V12M"),
        0x0007 => Some("Scyrox V12L-U"),
        0x0009 => Some("Scyrox V12M-U"),
        _ => None,
    }
}

/// User-defined device entry parsed from optional `custom_devices.txt` next to the executable.
/// Format per line: `VID,PID,协议ID,显示名[,wired|wireless]` (plain text, zero serde/JSON).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomDevice {
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    pub brand: Brand,
    pub connection: ConnectionMode,
    pub protocol: ProtocolKind,
    pub default_sensor: SensorKind,
}

impl CustomDevice {
    pub fn to_device_spec(&self) -> DeviceSpec {
        DeviceSpec {
            vid: self.vid,
            pid: self.pid,
            default_name: "Custom Device",
            brand: self.brand,
            connection: self.connection,
            protocol: self.protocol,
            default_sensor: self.default_sensor,
        }
    }
}

/// Resolved device entry (either built-in compile-time table or external `custom_devices.txt`).
#[derive(Clone, Copy, Debug)]
pub struct ResolvedDevice<'a> {
    pub spec: DeviceSpec,
    pub display_name: &'a str,
    pub is_custom: bool,
}

fn parse_hex_u16(raw: &str) -> Option<u16> {
    let s = raw.trim();
    let hex = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    if hex.is_empty() || hex.len() > 4 {
        return None;
    }
    u16::from_str_radix(hex, 16).ok()
}

fn parse_protocol_id(raw: &str) -> Option<ProtocolKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "compx17" | "compx" | "pulsar" | "atk" => Some(ProtocolKind::Compx17),
        "scyrox64" | "scyrox" => Some(ProtocolKind::Scyrox64),
        "nordic54" | "nrf54" => Some(ProtocolKind::Nordic54),
        _ => None,
    }
}

fn infer_brand_and_sensor(vid: u16, protocol: ProtocolKind) -> (Brand, SensorKind) {
    let brand = match vid {
        VID_PULSAR => Brand::Pulsar,
        VID_ATK => Brand::Atk,
        VID_SCYROX_V2 | VID_COMPX => Brand::Scyrox,
        _ => match protocol {
            ProtocolKind::Scyrox64 => Brand::Scyrox,
            ProtocolKind::Nordic54 => Brand::Atk,
            ProtocolKind::Compx17 => Brand::Pulsar,
        },
    };
    let sensor = match protocol {
        ProtocolKind::Compx17 => match brand {
            Brand::Pulsar => SensorKind::Pulsar3955,
            Brand::Atk => SensorKind::AtkUltra,
            Brand::Scyrox => SensorKind::Scyrox3955,
        },
        ProtocolKind::Scyrox64 | ProtocolKind::Nordic54 => SensorKind::Native,
    };
    (brand, sensor)
}

/// Parses plain-text `custom_devices.txt` (`VID,PID,协议ID,显示名[,wired|wireless]`).
pub fn parse_custom_devices_str(content: &str) -> Vec<CustomDevice> {
    let mut out = Vec::new();
    let cleaned = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    for raw_line in cleaned.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let parts: Vec<&str> = line.splitn(5, ',').map(str::trim).collect();
        if parts.len() < 4 {
            continue;
        }
        let Some(vid) = parse_hex_u16(parts[0]) else {
            continue;
        };
        let Some(pid) = parse_hex_u16(parts[1]) else {
            continue;
        };
        let Some(protocol) = parse_protocol_id(parts[2]) else {
            continue;
        };
        let name = parts[3].trim();
        if name.is_empty() {
            continue;
        }
        let connection = match parts.get(4).map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("wired") | Some("usb") => ConnectionMode::Wired,
            Some("wireless") | Some("2.4g") | Some("dongle") => ConnectionMode::Wireless,
            _ => lookup_device(vid, pid)
                .map(|s| s.connection)
                .unwrap_or(ConnectionMode::Wireless),
        };
        let (brand, default_sensor) = match lookup_device(vid, pid) {
            Some(builtin) if builtin.protocol == protocol => {
                (builtin.brand, builtin.default_sensor)
            }
            _ => infer_brand_and_sensor(vid, protocol),
        };
        if let Some(existing) = out
            .iter_mut()
            .find(|d: &&mut CustomDevice| d.vid == vid && d.pid == pid)
        {
            existing.name = name.to_string();
            existing.brand = brand;
            existing.connection = connection;
            existing.protocol = protocol;
            existing.default_sensor = default_sensor;
        } else {
            out.push(CustomDevice {
                vid,
                pid,
                name: name.to_string(),
                brand,
                connection,
                protocol,
                default_sensor,
            });
        }
    }
    out
}

/// Loads optional `custom_devices.txt` from the executable's directory (returns empty if absent).
pub fn load_custom_devices_next_to_exe() -> Vec<CustomDevice> {
    let Ok(exe) = std::env::current_exe() else {
        return Vec::new();
    };
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    match std::fs::read_to_string(dir.join("custom_devices.txt")) {
        Ok(text) => parse_custom_devices_str(&text),
        Err(_) => Vec::new(),
    }
}

/// Resolves `(vid, pid)` against custom devices first (allowing name/protocol override), then static table.
pub fn resolve_device<'a>(
    vid: u16,
    pid: u16,
    custom: &'a [CustomDevice],
) -> Option<ResolvedDevice<'a>> {
    if let Some(c) = custom.iter().find(|d| d.vid == vid && d.pid == pid) {
        return Some(ResolvedDevice {
            spec: c.to_device_spec(),
            display_name: c.name.as_str(),
            is_custom: true,
        });
    }
    lookup_device(vid, pid).map(|spec| ResolvedDevice {
        spec: *spec,
        display_name: spec.default_name,
        is_custom: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_five_mice_are_registered() {
        // 1. Pulsar TenZ 2.0 (receivers + wired range)
        assert_eq!(
            lookup_device(0x3710, 0x5601).unwrap().protocol,
            ProtocolKind::Compx17
        );
        assert_eq!(
            lookup_pulsar_cid_mid(87, 107),
            Some(("Pulsar TenZ 2.0 Mini Misty Blue", SensorKind::Pulsar3955))
        );
        assert_eq!(
            lookup_pulsar_cid_mid(87, 122),
            Some((
                "Pulsar TenZ Signature Edition 2.0 Medium",
                SensorKind::Pulsar3955
            ))
        );

        // 2. Pulsar X2H CrazyLight
        assert_eq!(
            lookup_device(0x3710, 0x5406).unwrap().protocol,
            ProtocolKind::Compx17
        );
        assert_eq!(
            lookup_device(0x3710, 0x3509).unwrap().default_name,
            "Pulsar X2H CrazyLight Mini"
        );
        assert_eq!(
            lookup_pulsar_cid_mid(87, 23),
            Some(("Pulsar X2H CrazyLight Mini", SensorKind::PulsarX1))
        );
        assert_eq!(
            lookup_pulsar_cid_mid(87, 29),
            Some(("Pulsar X2H CrazyLight Medium", SensorKind::PulsarX1))
        );

        // 3 & 4. Scyrox V8s & V6s (both 395A 64B and 3554 CompX revisions)
        assert_eq!(
            lookup_device(0x395A, 0x000E).unwrap().protocol,
            ProtocolKind::Scyrox64
        );
        assert_eq!(
            lookup_device(0x395A, 0x000B).unwrap().default_name,
            "Scyrox V6s"
        );
        assert_eq!(
            lookup_device(0x395A, 0x000D).unwrap().default_name,
            "Scyrox V8s"
        );
        assert_eq!(lookup_scyrox_v2_paired(0x395A, 0x000B), Some("Scyrox V6s"));
        assert_eq!(lookup_scyrox_v2_paired(0x395A, 0x000D), Some("Scyrox V8s"));
        assert_eq!(
            lookup_device(0x3554, 0xF517).unwrap().protocol,
            ProtocolKind::Compx17
        );

        // 5. ATK F1 V2
        assert_eq!(
            lookup_device(0x373B, 0x11D9).unwrap().protocol,
            ProtocolKind::Compx17
        );
        assert_eq!(
            lookup_device(0x373B, 0x11E4).unwrap().default_name,
            "ATK F1 Ultimate 2.0"
        );
        assert_eq!(
            lookup_atk_cid_mid(1, 8),
            Some(("ATK F1 Ultimate 2.0", SensorKind::AtkUltra))
        );

        // Ordinary generic USB devices are ignored
        assert!(lookup_device(0x046D, 0xC077).is_none());
    }

    #[test]
    fn parses_custom_devices_txt_and_resolves_overrides() {
        let cfg = "\u{FEFF}# comment line\n\n\
            0x3710,0x5599,compx17,Pulsar New Gen\n\
            395A,0099,scyrox64,Scyrox Future,wired\n\
            373B,1999,nordic54,ATK Future 54\n\
            3710,5504,compx17,My TenZ 2.0\n\
            invalid,line\n";
        let list = parse_custom_devices_str(cfg);
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].vid, 0x3710);
        assert_eq!(list[0].pid, 0x5599);
        assert_eq!(list[0].protocol, ProtocolKind::Compx17);
        assert_eq!(list[0].connection, ConnectionMode::Wireless);
        assert_eq!(list[0].name, "Pulsar New Gen");

        assert_eq!(list[1].protocol, ProtocolKind::Scyrox64);
        assert_eq!(list[1].connection, ConnectionMode::Wired);
        assert_eq!(list[2].protocol, ProtocolKind::Nordic54);

        // Custom entry overrides built-in display name for 3710:5504
        let r = resolve_device(0x3710, 0x5504, &list).unwrap();
        assert!(r.is_custom);
        assert_eq!(r.display_name, "My TenZ 2.0");
        assert_eq!(r.spec.protocol, ProtocolKind::Compx17);

        // Built-in device not in custom list still resolves from static table
        let r2 = resolve_device(0x395A, 0x000D, &list).unwrap();
        assert!(!r2.is_custom);
        assert_eq!(r2.display_name, "Scyrox V8s");
    }
}
