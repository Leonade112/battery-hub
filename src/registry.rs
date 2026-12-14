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
pub const VID_WLMOUSE: u16 = 0x36A7;
pub const VID_LAMZU_373E: u16 = 0x373E;
pub const VID_LAMZU_37B0: u16 = 0x37B0;
pub const VID_ZOWIE: u16 = 0x04A5;
pub const VID_MCHOSE_A5: u16 = 0x2023;
pub const VID_MCHOSE_3837: u16 = 0x3837;
pub const VID_MCHOSE_5253: u16 = 0x5253;
pub const VID_MCHOSE_41E4: u16 = 0x41E4;
pub const VID_RAZER: u16 = 0x1532;
pub const VID_LOGITECH: u16 = 0x046D;
pub const VID_VGN_391D: u16 = 0x391D;
pub const VID_FINALMOUSE: u16 = 0x361D;
pub const VID_RAPOO: u16 = 0x24AE;
pub const VID_ASUS_ROG: u16 = 0x0B05;
pub const VID_ENDGAME_GEAR: u16 = 0x3367;
pub const VID_VAXEE: u16 = 0x3057;
pub const VID_NINJUTSO_1915: u16 = 0x1915;
pub const VID_NINJUTSO_093A: u16 = 0x093A;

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
    Wlmouse,
    Lamzu,
    Zowie,
    Mchose,
    Razer,
    Logitech,
    Vgn,
    Finalmouse,
    Rapoo,
    AsusRog,
    EndgameGear,
    Vaxee,
    Ninjutso,
}

impl Brand {
    pub const COUNT: usize = 16;

    pub const fn index(self) -> usize {
        match self {
            Self::Pulsar => 0,
            Self::Scyrox => 1,
            Self::Atk => 2,
            Self::Wlmouse => 3,
            Self::Lamzu => 4,
            Self::Zowie => 5,
            Self::Mchose => 6,
            Self::Razer => 7,
            Self::Logitech => 8,
            Self::Vgn => 9,
            Self::Finalmouse => 10,
            Self::Rapoo => 11,
            Self::AsusRog => 12,
            Self::EndgameGear => 13,
            Self::Vaxee => 14,
            Self::Ninjutso => 15,
        }
    }
}

/// Wire protocol family spoken by a device's vendor HID collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolKind {
    /// CompX / Nordic 52833/52840 17-byte Report 0x08 (`FF02:0002`, `0x55` checksum).
    /// Used by Pulsar Bibimbap (`cMouse`), ATK F1 V2, Scyrox `3554`, and early LAMZU (`3554`).
    Compx17,
    /// Scyrox S-Center 2.0 64-byte Report 0x08 (`FF00:0002`, additive checksum at byte 63).
    /// Used by Scyrox V8s / V6s (`VID 0x395A`) and V12M.
    Scyrox64,
    /// CompX / Nordic nRF54L15 64-byte Report 0x08 (`FF05:0001`, command `0x72`).
    /// Used by ATK Zero and newer nRF54L15 BITMOUSE devices.
    Nordic54,
    /// WLmouse (`VID 0x36A7`) CompX Feature Report 0 (`FFFF:0000`, `feature_len <= 65`).
    /// Covers Beast X 8K / Mini / Pro / Max / Mini Pro / Beast G / Miao / Sword X / Strider / Ying / Huan / Huan M / Beast X V2 / 1K Receiver.
    Wlmouse,
    /// WLmouse Gen.1 Beast X 4K (`0xA887` / `0xA888`) Interrupt Report 0x04 (`0x1A` battery + `0x05` settings, read-only).
    Wlmouse4k,
    /// LAMZU Aurora (`VID 0x373E` strict PID whitelist & `VID 0x37B0`) CompX Feature Report 0 (`FFFF`, `feature_len <= 65`).
    Lamzu,
    /// BenQ ZOWIE (`VID 0x04A5`) driverless read-only battery/voltage protocol (CW `8005/8006` + U2/DW `8008/800A`).
    Zowie,
    /// MCHOSE multi-branch router (`2023` A5 Gen1 RO, `3837/5253/41E4` L7/M7/A7/K7 Feature-invert RW, `3837` M HUB V3+ RO, `3837:4245/418C` G3 V2 RO).
    Mchose,
    /// Razer (`VID 0x1532`) 91-byte Feature Report protocol (byte-88 XOR CRC, single-interface anti-fanout).
    Razer,
    /// Logitech (`VID 0x046D`) HID++ 2.0 protocol (`0xFF00` 7B/20B & BLE `0xFF43`, multi-slot receiver + `0x8100` onboard guard).
    Logitech,
    /// Finalmouse (`VID 0x361D`, `0xFF00`) ULX (mV curve + verified RW) & Starlight X (read-only).
    Finalmouse,
    /// Rapoo (`VID 0x24AE`) isolated 4-branch protocol (`0xBA` config RO, `BB B0` / `0x07` non-blocking passive RO, VT3SE RO).
    Rapoo,
    /// ASUS ROG / TUF (`VID 0x0B05`) 65B direct + OMNI (`1ACE` keyboard-filtered) + SpeedNova 8K (`1AD0` RO).
    AsusRog,
    /// Endgame Gear (`VID 0x3367`) collection-isolated Gen 1 WE (`FF02:0002` RW) vs Gen 2 4K (`FF01:0002` `0xA1` RO).
    EndgameGear,
    /// VAXEE (`VID 0x3057`, `FF05:0001` `0x0E`) Gen 1 driverless (`<= 0x1010` RO) vs Gen 2 WebHID (`0x1011..=0x1015` RW).
    Vaxee,
    /// Ninjutso (`1915` Sora V2 1K/8K & `093A` Sora V3 / TEN) strictly PID-whitelisted read-only protocol.
    Ninjutso,
}

/// Sensor DPI and LOD encoding profile for CompX 17-byte flash layouts and WLmouse tiers.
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
    /// Early LAMZU CompX (`3554`: Atlantis / Maya / Thorn): 4B 50-step DPI at `0x000C` (50..26000), LOD `1=1.0, 2=2.0 mm`.
    Lamzu3395,
    /// VGN / VXE CompX (`3554` / `373B` / `391D`): 4B 50-step DPI at `0x000C` (50..26000), LOD `3=0.7, 1=1.0, 2=2.0 mm`.
    Vgn3395,
    /// ATK PAW3950Ultra (F1 V2 Ultimate/Extreme/Leviatan): 4B DPI at `0x000C` (10..42000), LOD `(code+6)/10 mm`.
    AtkUltra,
    /// ATK PAW3395 / PAW3395Ultra (step 50): 4B DPI at `0x000C` (100..30000), LOD `(code+6)/10 mm`.
    AtkStep50,
    /// ATK PAW3955Master (F1 Ultimate 2.0+ / F1 V3+): 6B LE DPI at `0x1B00` (50..40000), LOD `(code+6)/10 mm`.
    AtkPaw3955Master,
    /// WLmouse 26,000 DPI tier (PAW3395: Beast X 8K / Mini / 4K): 50..=26000 (step 50), LOD `1.0 / 2.0 mm`.
    Wlmouse26k,
    /// WLmouse 30,000 DPI tier (PAW3950 HS: Beast X Pro / Max / Mini Pro / Beast G / Miao / Sword X / Strider / Ying / Huan): 50..=30000 (step 50), LOD `0.7 / 1.0 / 2.0 mm`.
    Wlmouse30k,
    /// WLmouse 50,000 DPI tier (Beast X V2 / Huan M): 50..=50000 (native 1-DPI step), LODMulti `0.7..=1.7 mm`.
    Wlmouse50k,
    /// Protocol does not use CompX flash sensor tables (e.g. Scyrox64 / Nordic54 / Zowie / Mchose / Razer / Logitech).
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
    // =========================================================================
    // 6. WLmouse (`VID 0x36A7`, verified against gm.wlmouse.gg/Config/env-models.json & OpenMouse)
    // =========================================================================
    entry(
        VID_WLMOUSE,
        0xA856,
        "WLmouse Beast X V2",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse50k,
    ),
    entry(
        VID_WLMOUSE,
        0xA857,
        "WLmouse Beast X V2",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse50k,
    ),
    entry(
        VID_WLMOUSE,
        0xA863,
        "WLmouse Huan",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA864,
        "WLmouse Huan",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA859,
        "WLmouse Huan M",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse50k,
    ),
    entry(
        VID_WLMOUSE,
        0xA860,
        "WLmouse Beast G",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA861,
        "WLmouse Beast G",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA866,
        "WLmouse Beast Miao",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA867,
        "WLmouse Beast Miao",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA868,
        "WLmouse Beast X Mini Pro",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA869,
        "WLmouse Beast X Mini Pro",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA870,
        "WLmouse Beast X Pro",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA871,
        "WLmouse Beast X Pro",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA872,
        "WLmouse Strider",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA873,
        "WLmouse Strider",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA874,
        "WLmouse Ying",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA875,
        "WLmouse Ying",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA878,
        "WLmouse Sword X",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA879,
        "WLmouse Sword X",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA880,
        "WLmouse Beast X Max",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA881,
        "WLmouse Beast X Max",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA882,
        "WLmouse 1K Receiver",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse30k,
    ),
    entry(
        VID_WLMOUSE,
        0xA883,
        "WLmouse Beast X 8K",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse26k,
    ),
    entry(
        VID_WLMOUSE,
        0xA884,
        "WLmouse Beast X 8K",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse26k,
    ),
    entry(
        VID_WLMOUSE,
        0xA885,
        "WLmouse Beast X Mini",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse26k,
    ),
    entry(
        VID_WLMOUSE,
        0xA886,
        "WLmouse Beast X Mini",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse,
        SensorKind::Wlmouse26k,
    ),
    // Gen.1 Beast X 4K (`0xA887` wireless / `0xA888` wired): Interrupt Report 0x04, read-only.
    entry(
        VID_WLMOUSE,
        0xA887,
        "WLmouse Beast X 4K",
        Brand::Wlmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Wlmouse4k,
        SensorKind::Wlmouse26k,
    ),
    entry(
        VID_WLMOUSE,
        0xA888,
        "WLmouse Beast X 4K",
        Brand::Wlmouse,
        ConnectionMode::Wired,
        ProtocolKind::Wlmouse4k,
        SensorKind::Wlmouse26k,
    ),
    // =========================================================================
    // 7. LAMZU (Early CompX 3554 + Aurora 373E strict whitelist & 37B0)
    // =========================================================================
    // Early CompX 17B (`VID 0x3554`: Atlantis / Maya / Thorn)
    entry(
        VID_COMPX,
        0xF50D,
        "LAMZU 1K Receiver",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Lamzu3395,
    ),
    entry(
        VID_COMPX,
        0xF50F,
        "LAMZU Atlantis / Maya / Thorn",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Lamzu3395,
    ),
    entry(
        VID_COMPX,
        0xF510,
        "LAMZU 4K Receiver",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Lamzu3395,
    ),
    // Aurora CompX Feature 0 (`VID 0x373E` — STRICT LAMZU-ONLY PID WHITELIST; excludes non-LAMZU OEMs!)
    entry(
        VID_LAMZU_373E,
        0x0016,
        "LAMZU Maya X V2",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_373E,
        0x001C,
        "LAMZU Maya X",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_373E,
        0x001D,
        "LAMZU Maya X (1K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_373E,
        0x001E,
        "LAMZU Maya X (8K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    // Aurora CompX Feature 0 (`VID 0x37B0` — LAMZU own VID; DFU bootloaders 0x0002/0004/0008/000A excluded!)
    entry(
        VID_LAMZU_37B0,
        0x0001,
        "LAMZU Aurora 8K Receiver",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0003,
        "LAMZU Aurora 1K Receiver",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0005,
        "LAMZU Tachi",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x000B,
        "LAMZU Tachi (1K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x000C,
        "LAMZU Tachi (8K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0007,
        "LAMZU Paro Aurora",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x000D,
        "LAMZU Paro Aurora (1K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x000E,
        "LAMZU Paro Aurora (8K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0009,
        "LAMZU Inca 8K",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x000F,
        "LAMZU Inca (1K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0010,
        "LAMZU Inca 8K",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0011,
        "LAMZU Maya",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0013,
        "LAMZU Maya (1K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0015,
        "LAMZU Maya (8K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0017,
        "LAMZU Thorn",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0019,
        "LAMZU Thorn (1K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x001B,
        "LAMZU Thorn (8K)",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x001F,
        "LAMZU Maya X V2",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0025,
        "LAMZU Atlantis OG Champion",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0027,
        "LAMZU Atlantis OG Champion",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x0028,
        "LAMZU Atlantis Mini",
        Brand::Lamzu,
        ConnectionMode::Wired,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    entry(
        VID_LAMZU_37B0,
        0x002B,
        "LAMZU Atlantis Mini",
        Brand::Lamzu,
        ConnectionMode::Wireless,
        ProtocolKind::Lamzu,
        SensorKind::Native,
    ),
    // =========================================================================
    // 8. BenQ ZOWIE (VID 0x04A5, strictly read-only driverless hardware)
    // =========================================================================
    entry(
        VID_ZOWIE,
        0x8005,
        "ZOWIE EC-CW",
        Brand::Zowie,
        ConnectionMode::Wired,
        ProtocolKind::Zowie,
        SensorKind::Native,
    ),
    entry(
        VID_ZOWIE,
        0x8006,
        "ZOWIE EC-CW",
        Brand::Zowie,
        ConnectionMode::Wireless,
        ProtocolKind::Zowie,
        SensorKind::Native,
    ),
    entry(
        VID_ZOWIE,
        0x8008,
        "ZOWIE U2 Wireless",
        Brand::Zowie,
        ConnectionMode::Wireless,
        ProtocolKind::Zowie,
        SensorKind::Native,
    ),
    entry(
        VID_ZOWIE,
        0x800A,
        "ZOWIE DW 4K Receiver",
        Brand::Zowie,
        ConnectionMode::Wireless,
        ProtocolKind::Zowie,
        SensorKind::Native,
    ),
    // =========================================================================
    // 9. MCHOSE (4 strictly isolated sub-protocol families)
    // =========================================================================
    // Branch 1: VID 0x2023 A5 Gen1 (CompX Feature 0 `0x83`, read-only)
    entry(
        VID_MCHOSE_A5,
        0xF013,
        "MCHOSE A5 Pro",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_A5,
        0xF015,
        "MCHOSE A5 Pro Max",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_A5,
        0xF017,
        "MCHOSE A5 Pro",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_A5,
        0xF018,
        "MCHOSE A5 Ultra",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_A5,
        0xF019,
        "MCHOSE A5 Pro Max",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    // Branch 2: Bitwise-inverted Feature `0x12`/`0x11` (L7 / M7 / A7 / K7, verified RW)
    entry(
        VID_MCHOSE_5253,
        0x1020,
        "MCHOSE L7 Ultra (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_5253,
        0x0011,
        "MCHOSE M7 Ultra",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_5253,
        0x1011,
        "MCHOSE M7 Ultra (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_5253,
        0x00B0,
        "MCHOSE A7 Ultra",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_5253,
        0x00B1,
        "MCHOSE A7 Ultra (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x1001,
        "MCHOSE L7 Pro (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x100A,
        "MCHOSE M7 Pro (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x100B,
        "MCHOSE A7 Pro (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x100C,
        "MCHOSE A7 Ultra (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x1012,
        "MCHOSE K7 Ultra (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x4015,
        "MCHOSE L7 Ultra",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x4018,
        "MCHOSE M7 Pro",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x4019,
        "MCHOSE A7 Pro",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x4021,
        "MCHOSE A7 Ultra",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x4023,
        "MCHOSE K7 Ultra",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_41E4,
        0x1101,
        "MCHOSE L7 Ultra+",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_41E4,
        0x1102,
        "MCHOSE L7 Ultra+",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    // Branch 3: VID 0x3837 M HUB `0x4D/0x0900` V3+ (read-only)
    entry(
        VID_MCHOSE_3837,
        0x1014,
        "MCHOSE A7 V2 / V3 (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x1016,
        "MCHOSE K7 V2 (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x1018,
        "MCHOSE L7 V2 (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x101C,
        "MCHOSE A7 V3 (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x101D,
        "MCHOSE A7 V3 Ultra (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x102C,
        "MCHOSE M7 V2 (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x102D,
        "MCHOSE K7 V2 Ultra (8K)",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x4028,
        "MCHOSE A7 V3",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    // Branch 4: `3837:4245` / `418C` G3 V2 (strictly isolated read-only!)
    entry(
        VID_MCHOSE_3837,
        0x4245,
        "MCHOSE G3 V2",
        Brand::Mchose,
        ConnectionMode::Wireless,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    entry(
        VID_MCHOSE_3837,
        0x418C,
        "MCHOSE G3 V2",
        Brand::Mchose,
        ConnectionMode::Wired,
        ProtocolKind::Mchose,
        SensorKind::Native,
    ),
    // =========================================================================
    // 10. Razer (VID 0x1532, 91-byte Feature Report, single-interface anti-fanout)
    // =========================================================================
    entry(
        VID_RAZER,
        0x007A,
        "Razer Viper Ultimate",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x007B,
        "Razer Viper Ultimate",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x007C,
        "Razer DeathAdder V2 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x007D,
        "Razer DeathAdder V2 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x0083,
        "Razer Basilisk X HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x0086,
        "Razer Basilisk Ultimate",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x0088,
        "Razer Basilisk Ultimate",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x008F,
        "Razer Naga Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x0090,
        "Razer Naga Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x0094,
        "Razer Orochi V2",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x009C,
        "Razer DeathAdder V2 X HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x009E,
        "Razer Viper Mini SE",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x009F,
        "Razer Viper Mini SE",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00A4,
        "Razer Mouse Dock Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00A5,
        "Razer Viper V2 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00A6,
        "Razer Viper V2 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00A7,
        "Razer Naga V2 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00A8,
        "Razer Naga V2 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00AA,
        "Razer Basilisk V3 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00AB,
        "Razer Basilisk V3 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00AF,
        "Razer Cobra Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00B0,
        "Razer Cobra Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00B3,
        "Razer HyperPolling Dongle",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00B4,
        "Razer Naga V2 HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00B6,
        "Razer DeathAdder V3 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00B7,
        "Razer DeathAdder V3 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00B8,
        "Razer Viper V3 HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00B9,
        "Razer Basilisk V3 X HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00BE,
        "Razer DeathAdder V4 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00BF,
        "Razer DeathAdder V4 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00C0,
        "Razer Viper V3 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00C1,
        "Razer Viper V3 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00C2,
        "Razer DeathAdder V3 Pro",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00C3,
        "Razer DeathAdder V3 Pro",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00C4,
        "Razer DeathAdder V3 HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00C5,
        "Razer DeathAdder V3 HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00CC,
        "Razer Basilisk V3 Pro 35K",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00CD,
        "Razer Basilisk V3 Pro 35K",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00DA,
        "Razer Cobra HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00DB,
        "Razer Cobra HyperSpeed",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00DE,
        "Razer Viper V3 Pro SE",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00DF,
        "Razer Viper V3 Pro SE",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00E0,
        "Razer Orochi V2 (2026)",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00EF,
        "Razer DeathAdder V4 Pro CF",
        Brand::Razer,
        ConnectionMode::Wired,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    entry(
        VID_RAZER,
        0x00F0,
        "Razer DeathAdder V4 Pro CF",
        Brand::Razer,
        ConnectionMode::Wireless,
        ProtocolKind::Razer,
        SensorKind::Native,
    ),
    // =========================================================================
    // 11. Logitech (VID 0x046D, HID++ 2.0 receivers + direct-connect wireless mice)
    // Generic wired-only office mice (e.g. 0xC077) are intentionally excluded!
    // =========================================================================
    // Wireless receivers (Lightspeed / Bolt / Unifying — multi-slot 1..=6, mice only)
    entry(
        VID_LOGITECH,
        0xC52B,
        "Logitech Unifying Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC539,
        "Logitech LIGHTSPEED Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC53A,
        "Logitech POWERPLAY Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC53F,
        "Logitech LIGHTSPEED Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC541,
        "Logitech LIGHTSPEED Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC545,
        "Logitech LIGHTSPEED Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC547,
        "Logitech LIGHTSPEED Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC548,
        "Logitech Logi Bolt Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC54D,
        "Logitech LIGHTSPEED 8K Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC551,
        "Logitech LIGHTSPEED Receiver",
        Brand::Logitech,
        ConnectionMode::Wireless,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    // Direct-connect USB charging modes for Logitech wireless gaming mice (`dev_idx = 0xFF`)
    entry(
        VID_LOGITECH,
        0xC082,
        "Logitech G403 Wireless",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC086,
        "Logitech G903 LIGHTSPEED",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC088,
        "Logitech G Pro Wireless",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC08D,
        "Logitech G502 LIGHTSPEED",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC090,
        "Logitech G703 HERO",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC091,
        "Logitech G903 HERO",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC094,
        "Logitech G Pro X Superlight",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC095,
        "Logitech G502 X PLUS",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC096,
        "Logitech G705",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC097,
        "Logitech G303 Shroud Edition",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC098,
        "Logitech G502 X LIGHTSPEED",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC09A,
        "Logitech G PRO 2 LIGHTSPEED",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC09B,
        "Logitech PRO X SUPERLIGHT 2",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    entry(
        VID_LOGITECH,
        0xC0A0,
        "Logitech PRO X SUPERLIGHT 2 DEX",
        Brand::Logitech,
        ConnectionMode::Wired,
        ProtocolKind::Logitech,
        SensorKind::Native,
    ),
    // =========================================================================
    // 10. VGN / VXE (Reuses CompX17 `FF02:0002` & Nordic54 `FF05:0001`)
    // 1K receivers (`F503/F58E/1085/FB50/104D`) enforce <=1000 Hz; unverified 391D / NK stay read-only.
    // =========================================================================
    entry(
        VID_COMPX,
        0xF58A,
        "VXE Dragonfly R1",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xF58C,
        "VXE Dragonfly R1",
        Brand::Vgn,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xF58E,
        "VXE R1 SE+",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_ATK,
        0x1085,
        "VXE R1 SE+",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xF58F,
        "VXE R1 SE+",
        Brand::Vgn,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xF503,
        "VGN Dragonfly F1",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xF505,
        "VGN Dragonfly F1 4K",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xF506,
        "VGN Dragonfly F1",
        Brand::Vgn,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB50,
        "VGN Dragonfly F1 SE",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_ATK,
        0x104D,
        "VXE MAD R (1K)",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_ATK,
        0x1040,
        "VXE MAD R",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_ATK,
        0x103F,
        "VXE MAD R",
        Brand::Vgn,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB56,
        "VGN Dragonfly F2 Master+",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB57,
        "VGN Dragonfly F2 Master+",
        Brand::Vgn,
        ConnectionMode::Wired,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB49,
        "VGN Dragonfly F2 Ultra+",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB3E,
        "VGN Y2 Ultra / F2 Pro Max",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB52,
        "VGN Y2 Master",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB54,
        "VGN Y2 Pro Max",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xF50B,
        "VGN Wireless Mouse",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_COMPX,
        0xFB58,
        "VGN Wireless Mouse",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    // VGN 391D CompX receivers (kept read-only in compx17::write_capabilities until verified)
    entry(
        VID_VGN_391D,
        0x102D,
        "VGN Dragonfly F2 MasterGT",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_VGN_391D,
        0x1039,
        "VGN Dragonfly 3 Mini SE+",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_VGN_391D,
        0x1A05,
        "VGN Wireless Mouse",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_VGN_391D,
        0x1A1A,
        "VGN Dragonfly 3 MasterGT",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_VGN_391D,
        0x1A2F,
        "VGN Y2 V2 MasterGT",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_VGN_391D,
        0x1A30,
        "VGN Dragonfly F2 Turbo",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_VGN_391D,
        0x1A31,
        "VGN Dragonfly F2 Turbo+",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    entry(
        VID_VGN_391D,
        0x1A32,
        "VGN Dragonfly F1 V2 SE+",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Compx17,
        SensorKind::Vgn3395,
    ),
    // VXE R1 NK / SE+ Nordic54 NearLink receivers (read-only via nordic54 guard)
    entry(
        VID_ATK,
        0x1216,
        "VXE R1 NK / ATK Nano",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    entry(
        VID_ATK,
        0x12DC,
        "VXE R1 SE+ NK",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    entry(
        VID_ATK,
        0x133F,
        "VXE R1 SE+ 1K",
        Brand::Vgn,
        ConnectionMode::Wireless,
        ProtocolKind::Nordic54,
        SensorKind::Native,
    ),
    // =========================================================================
    // 11. Finalmouse (`VID 0x361D`, `FF00`) — ULX (RW) & Starlight X (RO)
    // =========================================================================
    entry(
        VID_FINALMOUSE,
        0x0100,
        "Finalmouse UltralightX",
        Brand::Finalmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Finalmouse,
        SensorKind::Native,
    ),
    entry(
        VID_FINALMOUSE,
        0x0102,
        "Finalmouse UltralightX",
        Brand::Finalmouse,
        ConnectionMode::Wired,
        ProtocolKind::Finalmouse,
        SensorKind::Native,
    ),
    entry(
        VID_FINALMOUSE,
        0x0300,
        "Finalmouse Starlight X",
        Brand::Finalmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Finalmouse,
        SensorKind::Native,
    ),
    entry(
        VID_FINALMOUSE,
        0x0301,
        "Finalmouse Starlight X",
        Brand::Finalmouse,
        ConnectionMode::Wireless,
        ProtocolKind::Finalmouse,
        SensorKind::Native,
    ),
    entry(
        VID_FINALMOUSE,
        0x0310,
        "Finalmouse Starlight X",
        Brand::Finalmouse,
        ConnectionMode::Wired,
        ProtocolKind::Finalmouse,
        SensorKind::Native,
    ),
    entry(
        VID_FINALMOUSE,
        0x0311,
        "Finalmouse Starlight X",
        Brand::Finalmouse,
        ConnectionMode::Wired,
        ProtocolKind::Finalmouse,
        SensorKind::Native,
    ),
    // =========================================================================
    // 12. Rapoo (`VID 0x24AE`) — 4 isolated read-only branches (`0xBA`, `BB B0`, `0x07`, VT3SE)
    // =========================================================================
    entry(
        VID_RAPOO,
        0x1205,
        "Rapoo VT9 Pro 4K",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4405,
        "Rapoo VT9 Pro",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x185A,
        "Rapoo VT9 Pro",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1200,
        "Rapoo VT9 Air",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1211,
        "Rapoo VT9 Pro",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1601,
        "Rapoo VT9 Pro 4K",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1215,
        "Rapoo VT3 Pro",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1233,
        "Rapoo VT1 Pro Max",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1244,
        "Rapoo VT3 Pro Max",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1235,
        "Rapoo Wireless Mouse",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1870,
        "Rapoo MT760",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x189F,
        "Rapoo VT3SE",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1413,
        "Rapoo VT7",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4613,
        "Rapoo VT7",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1417,
        "Rapoo VT3 Max Gen2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4617,
        "Rapoo VT3 Max Gen2",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1412,
        "Rapoo VT3",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4612,
        "Rapoo VT3",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1416,
        "Rapoo VT7 Max",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4616,
        "Rapoo VT7 Max",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1410,
        "Rapoo VT0",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4610,
        "Rapoo VT0",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1420,
        "Rapoo VT0 Max",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4620,
        "Rapoo VT0 Max",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1415,
        "Rapoo VT1",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4615,
        "Rapoo VT1",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1444,
        "Rapoo VT1 Max",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4644,
        "Rapoo VT1 Max",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1411,
        "Rapoo VT3S",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4611,
        "Rapoo VT3S",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1421,
        "Rapoo VT3S Max",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4621,
        "Rapoo VT3S Max",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1414,
        "Rapoo VT9",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4614,
        "Rapoo VT9",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1418,
        "Rapoo VT9 Max",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4618,
        "Rapoo VT9 Max",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1462,
        "Rapoo VT3 V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4662,
        "Rapoo VT3 V2",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1464,
        "Rapoo VT3S V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4664,
        "Rapoo VT3S V2",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1466,
        "Rapoo VT9 V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4666,
        "Rapoo VT9 V2",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x14A5,
        "Rapoo VT3 Pro V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x46A5,
        "Rapoo VT3 Pro V2",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x14A9,
        "Rapoo VT9 Pro V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1B06,
        "Rapoo VT3 Max V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x4B06,
        "Rapoo VT3 Max V2",
        Brand::Rapoo,
        ConnectionMode::Wired,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1B0C,
        "Rapoo VT3 Air Max V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1B20,
        "Rapoo VT2 RT V2",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    entry(
        VID_RAPOO,
        0x1214,
        "Rapoo Wireless Mouse",
        Brand::Rapoo,
        ConnectionMode::Wireless,
        ProtocolKind::Rapoo,
        SensorKind::Native,
    ),
    // =========================================================================
    // 13. ASUS ROG / TUF (`VID 0x0B05`) — Direct 65B, OMNI (`1ACE`), SpeedNova 8K (`1AD0`)
    // =========================================================================
    entry(
        VID_ASUS_ROG,
        0x1ACE,
        "ASUS ROG OMNI Receiver",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1AD0,
        "ROG Harpe II Ace",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1C69,
        "ROG Harpe II Ace",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1B63,
        "ROG Harpe Ace Mini",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1B65,
        "ROG Harpe Ace Mini",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1B67,
        "ROG Harpe Ace Extreme",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A94,
        "ROG Harpe Ace Aim Lab Edition",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A92,
        "ROG Harpe Ace Aim Lab Edition",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1B16,
        "ROG Keris II Ace",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1C0C,
        "ROG Keris II Origin",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1D4C,
        "ROG Keris II Origin KJP",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A72,
        "ROG Gladius III Aimpoint",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A70,
        "ROG Gladius III Aimpoint",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1B0C,
        "ROG Gladius III Eva 2",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1B0A,
        "ROG Gladius III Eva 2",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x197F,
        "ROG Gladius III Wireless",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x197D,
        "ROG Gladius III Wireless",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A1A,
        "ROG Chakram X",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A18,
        "ROG Chakram X",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A68,
        "ROG Keris Wireless Aimpoint",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A66,
        "ROG Keris Wireless Aimpoint",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1979,
        "ROG Spatha X",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1977,
        "ROG Spatha X",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x19F4,
        "TUF Gaming M4 Wireless",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A8D,
        "TX Gaming Mouse",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1AF5,
        "TX Gaming Mouse Mini",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1AF3,
        "TX Gaming Mouse Mini",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1C57,
        "TUF Gaming Mini Miku",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1C56,
        "TUF Gaming Mini Miku",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    // Legacy 25%-step ROG wireless mice (read-only)
    entry(
        VID_ASUS_ROG,
        0x18E5,
        "ROG Chakram",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x18E3,
        "ROG Chakram",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1960,
        "ROG Keris Wireless",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x195E,
        "ROG Keris Wireless",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A59,
        "ROG Keris EVA Edition",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1A57,
        "ROG Keris EVA Edition",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1908,
        "ROG Pugio II",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1906,
        "ROG Pugio II",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1949,
        "ROG Strix Impact II Wireless",
        Brand::AsusRog,
        ConnectionMode::Wireless,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    entry(
        VID_ASUS_ROG,
        0x1947,
        "ROG Strix Impact II Wireless",
        Brand::AsusRog,
        ConnectionMode::Wired,
        ProtocolKind::AsusRog,
        SensorKind::Native,
    ),
    // =========================================================================
    // 14. Endgame Gear (`VID 0x3367`) — Collection-isolated Gen 1 WE (RW) vs Gen 2 4K (RO)
    // =========================================================================
    entry(
        VID_ENDGAME_GEAR,
        0x1960,
        "Endgame Gear XM2we",
        Brand::EndgameGear,
        ConnectionMode::Wireless,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    entry(
        VID_ENDGAME_GEAR,
        0x1961,
        "Endgame Gear OP1we",
        Brand::EndgameGear,
        ConnectionMode::Wireless,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    entry(
        VID_ENDGAME_GEAR,
        0x1962,
        "Endgame Gear OP1we",
        Brand::EndgameGear,
        ConnectionMode::Wired,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    entry(
        VID_ENDGAME_GEAR,
        0x1970,
        "Endgame Gear 4K / OP1we Receiver",
        Brand::EndgameGear,
        ConnectionMode::Wireless,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    entry(
        VID_ENDGAME_GEAR,
        0x1968,
        "Endgame Gear XM2w 4k",
        Brand::EndgameGear,
        ConnectionMode::Wired,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    entry(
        VID_ENDGAME_GEAR,
        0x1972,
        "Endgame Gear OP1w 4k",
        Brand::EndgameGear,
        ConnectionMode::Wired,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    entry(
        VID_ENDGAME_GEAR,
        0x1982,
        "Endgame Gear XM2w 4k v2",
        Brand::EndgameGear,
        ConnectionMode::Wired,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    entry(
        VID_ENDGAME_GEAR,
        0x1984,
        "Endgame Gear OP1w 4k v2",
        Brand::EndgameGear,
        ConnectionMode::Wired,
        ProtocolKind::EndgameGear,
        SensorKind::Native,
    ),
    // =========================================================================
    // 15. VAXEE (`VID 0x3057`) — Gen 1 Driverless (RO) vs Gen 2 WebHID (RW)
    // =========================================================================
    entry(
        VID_VAXEE,
        0x0005,
        "VAXEE Wireless Receiver",
        Brand::Vaxee,
        ConnectionMode::Wireless,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1001,
        "VAXEE 1K Receiver",
        Brand::Vaxee,
        ConnectionMode::Wireless,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1002,
        "VAXEE 4K Receiver",
        Brand::Vaxee,
        ConnectionMode::Wireless,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x2001,
        "VAXEE 4K Receiver",
        Brand::Vaxee,
        ConnectionMode::Wireless,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x2002,
        "VAXEE 8K Receiver",
        Brand::Vaxee,
        ConnectionMode::Wireless,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1003,
        "VAXEE XE Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1004,
        "VAXEE NP-01S Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1005,
        "VAXEE Outset AX Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1006,
        "VAXEE NP-01 Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1007,
        "VAXEE XE-S Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1008,
        "VAXEE XE-S-L Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1009,
        "VAXEE x Ninjutso Sora",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1010,
        "VAXEE E1 Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1011,
        "VAXEE NP-01S V2 Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1012,
        "VAXEE XE V2 Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1013,
        "VAXEE NP-01S Ergo Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1014,
        "VAXEE NP-01S V3 Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    entry(
        VID_VAXEE,
        0x1015,
        "VAXEE NP-01 Ergo Wireless",
        Brand::Vaxee,
        ConnectionMode::Wired,
        ProtocolKind::Vaxee,
        SensorKind::Native,
    ),
    // =========================================================================
    // 16. Ninjutso (`1915` Sora V2 & `093A` Sora V3 / TEN) — Strict PID Whitelist (RO)
    // =========================================================================
    entry(
        VID_NINJUTSO_1915,
        0xAE1C,
        "Ninjutso Sora V2",
        Brand::Ninjutso,
        ConnectionMode::Wireless,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE11,
        "Ninjutso Sora V2",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE12,
        "Ninjutso Sora V2",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE13,
        "Ninjutso Sora V2",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE14,
        "Ninjutso Sora V2",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE15,
        "Ninjutso Sora V2",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE16,
        "Ninjutso Sora V2",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE8A,
        "Ninjutso Sora V2 8K",
        Brand::Ninjutso,
        ConnectionMode::Wireless,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_1915,
        0xAE8C,
        "Ninjutso Sora V2 8K",
        Brand::Ninjutso,
        ConnectionMode::Wireless,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_093A,
        0xEB02,
        "Ninjutso Sora V3",
        Brand::Ninjutso,
        ConnectionMode::Wireless,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_093A,
        0xE010,
        "Ninjutso Sora V3",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_093A,
        0xEB01,
        "Ninjutso TEN / TEN Air",
        Brand::Ninjutso,
        ConnectionMode::Wireless,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_093A,
        0xE020,
        "Ninjutso TEN / TEN Air",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
        SensorKind::Native,
    ),
    entry(
        VID_NINJUTSO_093A,
        0xEA01,
        "Ninjutso TEN / TEN Air",
        Brand::Ninjutso,
        ConnectionMode::Wired,
        ProtocolKind::Ninjutso,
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
    matches!(
        vid,
        VID_PULSAR
            | VID_SCYROX_V2
            | VID_ATK
            | VID_COMPX
            | VID_WLMOUSE
            | VID_LAMZU_373E
            | VID_LAMZU_37B0
            | VID_ZOWIE
            | VID_MCHOSE_A5
            | VID_MCHOSE_3837
            | VID_MCHOSE_5253
            | VID_MCHOSE_41E4
            | VID_RAZER
            | VID_LOGITECH
            | VID_VGN_391D
            | VID_FINALMOUSE
            | VID_RAPOO
            | VID_ASUS_ROG
            | VID_ENDGAME_GEAR
            | VID_VAXEE
            | VID_NINJUTSO_1915
            | VID_NINJUTSO_093A
    )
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
        | Brand::Ninjutso => None,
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

/// Resolves a WLmouse paired mouse PID (returned by `target=1, page=0, cmd=0x8B` on 1K / 8K dongles).
pub const fn lookup_wlmouse_paired_pid(pid: u16) -> Option<(&'static str, SensorKind)> {
    match pid {
        0xA856 | 0xA857 => Some(("WLmouse Beast X V2", SensorKind::Wlmouse50k)),
        0xA859 => Some(("WLmouse Huan M", SensorKind::Wlmouse50k)),
        0xA860 | 0xA861 => Some(("WLmouse Beast G", SensorKind::Wlmouse30k)),
        0xA863 | 0xA864 => Some(("WLmouse Huan", SensorKind::Wlmouse30k)),
        0xA866 | 0xA867 => Some(("WLmouse Beast Miao", SensorKind::Wlmouse30k)),
        0xA868 | 0xA869 => Some(("WLmouse Beast X Mini Pro", SensorKind::Wlmouse30k)),
        0xA870 | 0xA871 => Some(("WLmouse Beast X Pro", SensorKind::Wlmouse30k)),
        0xA872 | 0xA873 => Some(("WLmouse Strider", SensorKind::Wlmouse30k)),
        0xA874 | 0xA875 => Some(("WLmouse Ying", SensorKind::Wlmouse30k)),
        0xA878 | 0xA879 => Some(("WLmouse Sword X", SensorKind::Wlmouse30k)),
        0xA880 | 0xA881 => Some(("WLmouse Beast X Max", SensorKind::Wlmouse30k)),
        0xA883 | 0xA884 => Some(("WLmouse Beast X 8K", SensorKind::Wlmouse26k)),
        0xA885 | 0xA886 => Some(("WLmouse Beast X Mini", SensorKind::Wlmouse26k)),
        0xA887 | 0xA888 => Some(("WLmouse Beast X 4K", SensorKind::Wlmouse26k)),
        _ => None,
    }
}

/// Maps unambiguous WLmouse 1-to-1 wired USB PIDs to their paired wireless receiver PID so wired
/// charging and wireless usage share the exact same smoothing cache entry even when the dongle is
/// unplugged. (`A864` Huan and `A859` Huan M share `A863` and are paired via `resolve_canonical_key`.)
pub const fn wlmouse_canonical_pid(pid: u16) -> u16 {
    match pid {
        0xA857 => 0xA856,
        0xA861 => 0xA860,
        0xA867 => 0xA866,
        0xA869 => 0xA868,
        0xA871 => 0xA870,
        0xA873 => 0xA872,
        0xA875 => 0xA874,
        0xA879 => 0xA878,
        0xA881 => 0xA880,
        0xA884 => 0xA883,
        0xA886 => 0xA885,
        0xA888 => 0xA887,
        _ => pid,
    }
}

/// Hardware maximum polling rate in Hz for WLmouse PIDs (from `gm.wlmouse.gg/Config/env-models.json`).
pub const fn wlmouse_max_polling_hz(pid: u16, connection: ConnectionMode) -> u16 {
    match pid {
        // Universal 1K receiver is strictly capped at 1000 Hz.
        0xA882 => 1000,
        // Gen.1 Beast X 4K: 4K wireless, 1K wired.
        0xA887 => 4000,
        0xA888 => 1000,
        // Wired 8K-capable models per official env-models.json (`PollingRateWired` up to 8000).
        0xA857 | 0xA864 | 0xA859 | 0xA861 => 8000,
        _ => match connection {
            ConnectionMode::Wired => 1000,
            ConnectionMode::Wireless => 8000,
        },
    }
}

/// User-defined device entry parsed from optional `custom_devices.txt` next to the executable.
/// Format per line: `VID,PID,协议ID,显示名[,wired|wireless[,任务栏简称]]` (plain text, zero serde/JSON).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomDevice {
    pub vid: u16,
    pub pid: u16,
    pub name: String,
    pub short_name: Option<String>,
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
    pub short_name: Option<&'a str>,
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
        "wlmouse" | "wl" | "wlx" => Some(ProtocolKind::Wlmouse),
        "wlmouse4k" | "wl4k" | "beast4k" => Some(ProtocolKind::Wlmouse4k),
        "lamzu" | "aurora" => Some(ProtocolKind::Lamzu),
        "zowie" | "benq" => Some(ProtocolKind::Zowie),
        "mchose" => Some(ProtocolKind::Mchose),
        "razer" => Some(ProtocolKind::Razer),
        "logitech" | "logi" | "hidpp" => Some(ProtocolKind::Logitech),
        "finalmouse" | "fm" | "ulx" => Some(ProtocolKind::Finalmouse),
        "rapoo" => Some(ProtocolKind::Rapoo),
        "asus" | "asus_rog" | "rog" => Some(ProtocolKind::AsusRog),
        "endgame" | "endgame_gear" | "egg" => Some(ProtocolKind::EndgameGear),
        "vaxee" => Some(ProtocolKind::Vaxee),
        "ninjutso" | "sora" => Some(ProtocolKind::Ninjutso),
        _ => None,
    }
}

fn infer_brand_and_sensor(vid: u16, protocol: ProtocolKind) -> (Brand, SensorKind) {
    let brand = match vid {
        VID_PULSAR => Brand::Pulsar,
        VID_ATK => Brand::Atk,
        VID_SCYROX_V2 | VID_COMPX => Brand::Scyrox,
        VID_WLMOUSE => Brand::Wlmouse,
        VID_LAMZU_373E | VID_LAMZU_37B0 => Brand::Lamzu,
        VID_ZOWIE => Brand::Zowie,
        VID_MCHOSE_A5 | VID_MCHOSE_3837 | VID_MCHOSE_5253 | VID_MCHOSE_41E4 => Brand::Mchose,
        VID_RAZER => Brand::Razer,
        VID_LOGITECH => Brand::Logitech,
        VID_VGN_391D => Brand::Vgn,
        VID_FINALMOUSE => Brand::Finalmouse,
        VID_RAPOO => Brand::Rapoo,
        VID_ASUS_ROG => Brand::AsusRog,
        VID_ENDGAME_GEAR => Brand::EndgameGear,
        VID_VAXEE => Brand::Vaxee,
        VID_NINJUTSO_1915 | VID_NINJUTSO_093A => Brand::Ninjutso,
        _ => match protocol {
            ProtocolKind::Scyrox64 => Brand::Scyrox,
            ProtocolKind::Nordic54 => Brand::Atk,
            ProtocolKind::Compx17 => Brand::Pulsar,
            ProtocolKind::Wlmouse | ProtocolKind::Wlmouse4k => Brand::Wlmouse,
            ProtocolKind::Lamzu => Brand::Lamzu,
            ProtocolKind::Zowie => Brand::Zowie,
            ProtocolKind::Mchose => Brand::Mchose,
            ProtocolKind::Razer => Brand::Razer,
            ProtocolKind::Logitech => Brand::Logitech,
            ProtocolKind::Finalmouse => Brand::Finalmouse,
            ProtocolKind::Rapoo => Brand::Rapoo,
            ProtocolKind::AsusRog => Brand::AsusRog,
            ProtocolKind::EndgameGear => Brand::EndgameGear,
            ProtocolKind::Vaxee => Brand::Vaxee,
            ProtocolKind::Ninjutso => Brand::Ninjutso,
        },
    };
    let sensor = match protocol {
        ProtocolKind::Compx17 => match brand {
            Brand::Pulsar => SensorKind::Pulsar3955,
            Brand::Atk => SensorKind::AtkUltra,
            Brand::Scyrox => SensorKind::Scyrox3955,
            Brand::Lamzu => SensorKind::Lamzu3395,
            Brand::Vgn => SensorKind::Vgn3395,
            Brand::Wlmouse => SensorKind::Wlmouse30k,
            Brand::Zowie
            | Brand::Mchose
            | Brand::Razer
            | Brand::Logitech
            | Brand::Finalmouse
            | Brand::Rapoo
            | Brand::AsusRog
            | Brand::EndgameGear
            | Brand::Vaxee
            | Brand::Ninjutso => SensorKind::Native,
        },
        ProtocolKind::Wlmouse => SensorKind::Wlmouse30k,
        ProtocolKind::Wlmouse4k => SensorKind::Wlmouse26k,
        ProtocolKind::Scyrox64
        | ProtocolKind::Nordic54
        | ProtocolKind::Lamzu
        | ProtocolKind::Zowie
        | ProtocolKind::Mchose
        | ProtocolKind::Razer
        | ProtocolKind::Logitech
        | ProtocolKind::Finalmouse
        | ProtocolKind::Rapoo
        | ProtocolKind::AsusRog
        | ProtocolKind::EndgameGear
        | ProtocolKind::Vaxee
        | ProtocolKind::Ninjutso => SensorKind::Native,
    };
    (brand, sensor)
}

fn clamp_short_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(5).collect())
}

/// Parses plain-text `custom_devices.txt` (`VID,PID,协议ID,显示名[,wired|wireless[,任务栏简称]]`).
pub fn parse_custom_devices_str(content: &str) -> Vec<CustomDevice> {
    let mut out = Vec::new();
    let cleaned = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    for raw_line in cleaned.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let parts: Vec<&str> = line.splitn(6, ',').map(str::trim).collect();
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
        let short_name = parts.get(5).and_then(|s| clamp_short_label(s));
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
            existing.short_name = short_name;
            existing.brand = brand;
            existing.connection = connection;
            existing.protocol = protocol;
            existing.default_sensor = default_sensor;
        } else {
            out.push(CustomDevice {
                vid,
                pid,
                name: name.to_string(),
                short_name,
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
            short_name: c.short_name.as_deref(),
            is_custom: true,
        });
    }
    lookup_device(vid, pid).map(|spec| ResolvedDevice {
        spec: *spec,
        display_name: spec.default_name,
        short_name: None,
        is_custom: false,
    })
}

/// Compact `<= 5`-character label for the multi-device taskbar micro-capsule row 1.
/// Prefers an explicit `custom_devices.txt` 6th-column short name when supplied.
pub fn short_taskbar_name(display_name: &str, custom_short: Option<&str>) -> String {
    if let Some(short) = custom_short.and_then(clamp_short_label) {
        return short;
    }
    let lower = display_name.to_ascii_lowercase();
    let known: Option<&'static str> = if lower.contains("tenz") {
        Some("TenZ")
    } else if lower.contains("x2h") {
        Some("X2H")
    } else if lower.contains("x2n") {
        Some("X2N")
    } else if lower.contains("x2f") {
        Some("X2F")
    } else if lower.contains("xlite") {
        Some("Xlite")
    } else if lower.contains("feinmann") {
        Some("F01")
    } else if lower.contains("zywoo") {
        Some("ZywOo")
    } else if lower.contains("susanto") {
        Some("Susa2")
    } else if lower.contains("la-2") {
        Some("LA-2")
    } else if lower.contains("fs-1") {
        Some("FS-1")
    } else if lower.contains("x2 crazylight 2") {
        Some("X2CL2")
    } else if lower.contains("x2 ") || lower.ends_with("x2") {
        Some("X2")
    } else if lower.contains("x3") {
        Some("X3")
    } else if lower.contains("v8s") {
        Some("V8s")
    } else if lower.contains("v6s") {
        Some("V6s")
    } else if lower.contains("v12m") {
        Some("V12M")
    } else if lower.contains("v12l") {
        Some("V12L")
    } else if lower.contains("scyrox") && lower.contains("v8") {
        Some("V8")
    } else if lower.contains("scyrox") && lower.contains("v6") {
        Some("V6")
    } else if lower.contains("f1 v3") || lower.contains("f1v3") {
        Some("F1V3")
    } else if lower.contains("f1") && (lower.contains("2.0") || lower.contains("v2")) {
        Some("F1V2")
    } else if lower.contains("atk f1") {
        Some("F1")
    } else if lower.contains("atk a9") {
        Some("A9")
    } else if lower.contains("atk zero") {
        Some("Zero")
    } else if lower.contains("beast x v2") {
        Some("BXv2")
    } else if lower.contains("mini pro") {
        Some("BMPro")
    } else if lower.contains("beast") && lower.contains("mini") {
        Some("BMini")
    } else if lower.contains("beast x pro") {
        Some("BXPro")
    } else if lower.contains("beast") && lower.contains("max") {
        Some("BXMax")
    } else if lower.contains("beast x 4k") {
        Some("BX4K")
    } else if lower.contains("beast g") {
        Some("BstG")
    } else if lower.contains("miao") {
        Some("Miao")
    } else if lower.contains("beast") {
        Some("Beast")
    } else if lower.contains("sword") {
        Some("Sword")
    } else if lower.contains("strider") {
        Some("Strid")
    } else if lower.contains("ying") {
        Some("Ying")
    } else if lower.contains("huan m") {
        Some("HuanM")
    } else if lower.contains("huan") {
        Some("Huan")
    } else if lower.contains("wlmouse 1k") {
        Some("WL1K")
    } else if lower.contains("maya x v2") {
        Some("MXv2")
    } else if lower.contains("maya x") {
        Some("MayaX")
    } else if lower.contains("maya") {
        Some("Maya")
    } else if lower.contains("inca") {
        Some("Inca")
    } else if lower.contains("paro") {
        Some("Paro")
    } else if lower.contains("tachi") {
        Some("Tachi")
    } else if lower.contains("thorn") {
        Some("Thorn")
    } else if lower.contains("atlantis") {
        Some("Atlan")
    } else if lower.contains("lamzu") {
        Some("Lamzu")
    } else if lower.contains("ec-cw") {
        Some("EC-CW")
    } else if lower.contains("zowie") && lower.contains("u2") {
        Some("U2")
    } else if lower.contains("zowie") {
        Some("Zowie")
    } else if lower.contains("g3 v2") {
        Some("G3V2")
    } else if lower.contains("mchose") && lower.contains("l7") {
        Some("L7")
    } else if lower.contains("mchose") && lower.contains("m7") {
        Some("M7")
    } else if lower.contains("mchose") && lower.contains("a7") {
        Some("A7")
    } else if lower.contains("mchose") && lower.contains("k7") {
        Some("K7")
    } else if lower.contains("mchose") && lower.contains("a5") {
        Some("A5")
    } else if lower.contains("mchose") {
        Some("MCH")
    } else if lower.contains("viper v3") {
        Some("VV3P")
    } else if lower.contains("viper v2") {
        Some("VV2P")
    } else if lower.contains("viper mini") {
        Some("VMSE")
    } else if lower.contains("viper") {
        Some("Viper")
    } else if lower.contains("deathadder v4") {
        Some("DAV4")
    } else if lower.contains("deathadder v3") {
        Some("DAV3")
    } else if lower.contains("deathadder") {
        Some("DA")
    } else if lower.contains("basilisk") {
        Some("Bslk")
    } else if lower.contains("cobra") {
        Some("Cobra")
    } else if lower.contains("orochi") {
        Some("Orchi")
    } else if lower.contains("naga") {
        Some("Naga")
    } else if lower.contains("razer") {
        Some("Razer")
    } else if lower.contains("superlight 2 dex") {
        Some("GPX2D")
    } else if lower.contains("superlight 2") || lower.contains("pro x 2") {
        Some("GPX2")
    } else if lower.contains("superlight") {
        Some("GPX")
    } else if lower.contains("g pro 2") || lower.contains("pro 2") {
        Some("GPW2")
    } else if lower.contains("g pro") {
        Some("GPW")
    } else if lower.contains("g502") {
        Some("G502")
    } else if lower.contains("g303") {
        Some("G303")
    } else if lower.contains("g703") {
        Some("G703")
    } else if lower.contains("g903") {
        Some("G903")
    } else if lower.contains("mx master") {
        Some("MXM")
    } else if lower.contains("mad r") {
        Some("MadR")
    } else if lower.contains("vxe") && lower.contains("r1") {
        Some("R1")
    } else if lower.contains("vgn") && lower.contains("f2") {
        Some("F2")
    } else if lower.contains("vgn") && lower.contains("y2") {
        Some("Y2")
    } else if lower.contains("vgn") && lower.contains("f1") {
        Some("VGNF1")
    } else if lower.contains("vgn") || lower.contains("vxe") {
        Some("VGN")
    } else if lower.contains("ultralightx") || lower.contains("ulx") {
        Some("ULX")
    } else if lower.contains("starlight") {
        Some("SLX")
    } else if lower.contains("finalmouse") {
        Some("FM")
    } else if lower.contains("vt9") {
        Some("VT9")
    } else if lower.contains("vt7") {
        Some("VT7")
    } else if lower.contains("vt3s") {
        Some("VT3S")
    } else if lower.contains("vt3") {
        Some("VT3")
    } else if lower.contains("vt1") {
        Some("VT1")
    } else if lower.contains("mt760") {
        Some("MT760")
    } else if lower.contains("harpe ii") {
        Some("Hrp2")
    } else if lower.contains("harpe") && lower.contains("mini") {
        Some("HrpM")
    } else if lower.contains("harpe") {
        Some("Harpe")
    } else if lower.contains("keris ii") {
        Some("Krs2")
    } else if lower.contains("keris") {
        Some("Keris")
    } else if lower.contains("gladius") {
        Some("Glad3")
    } else if lower.contains("chakram") {
        Some("Chak")
    } else if lower.contains("rog") || lower.contains("asus") {
        Some("ROG")
    } else if lower.contains("op1w") {
        Some("OP1w")
    } else if lower.contains("op1we") {
        Some("OP1we")
    } else if lower.contains("xm2w") {
        Some("XM2w")
    } else if lower.contains("xm2we") {
        Some("XM2we")
    } else if lower.contains("endgame") {
        Some("EGG")
    } else if lower.contains("np-01s v3") {
        Some("NP1V3")
    } else if lower.contains("np-01s v2") {
        Some("NP1V2")
    } else if lower.contains("np-01s") {
        Some("NP01S")
    } else if lower.contains("np-01") {
        Some("NP01")
    } else if lower.contains("xe v2") {
        Some("XEv2")
    } else if lower.contains("xe-s") {
        Some("XE-S")
    } else if lower.contains("outset") || lower.contains("vaxee") && lower.contains("ax") {
        Some("AX")
    } else if lower.contains("vaxee") && lower.contains("e1") {
        Some("E1")
    } else if lower.contains("vaxee") {
        Some("Vaxee")
    } else if lower.contains("sora v3") {
        Some("SraV3")
    } else if lower.contains("sora v2") {
        Some("SraV2")
    } else if lower.contains("sora") {
        Some("Sora")
    } else if lower.contains("ninjutso") && lower.contains("ten") {
        Some("TEN")
    } else if lower.contains("ninjutso") {
        Some("Ninja")
    } else if lower.contains("rapoo") {
        Some("Rapoo")
    } else if lower.contains("logitech") {
        Some("Logi")
    } else if lower.contains("pulsar") {
        Some("Pulsa")
    } else if lower.contains("scyrox") {
        Some("Scyrx")
    } else if lower.contains("wlmouse") {
        Some("WL")
    } else {
        None
    };
    if let Some(s) = known {
        return s.to_string();
    }
    let stripped = display_name
        .trim()
        .strip_prefix("Pulsar ")
        .or_else(|| display_name.trim().strip_prefix("Scyrox "))
        .or_else(|| display_name.trim().strip_prefix("ATK "))
        .or_else(|| display_name.trim().strip_prefix("WLmouse "))
        .or_else(|| display_name.trim().strip_prefix("LAMZU "))
        .or_else(|| display_name.trim().strip_prefix("ZOWIE "))
        .or_else(|| display_name.trim().strip_prefix("MCHOSE "))
        .or_else(|| display_name.trim().strip_prefix("Razer "))
        .or_else(|| display_name.trim().strip_prefix("Logitech "))
        .or_else(|| display_name.trim().strip_prefix("VGN "))
        .or_else(|| display_name.trim().strip_prefix("VXE "))
        .or_else(|| display_name.trim().strip_prefix("Finalmouse "))
        .or_else(|| display_name.trim().strip_prefix("Rapoo "))
        .or_else(|| display_name.trim().strip_prefix("ASUS "))
        .or_else(|| display_name.trim().strip_prefix("ROG "))
        .or_else(|| display_name.trim().strip_prefix("Endgame Gear "))
        .or_else(|| display_name.trim().strip_prefix("VAXEE "))
        .or_else(|| display_name.trim().strip_prefix("Ninjutso "))
        .unwrap_or(display_name.trim());
    let compact: String = stripped
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '(' && *c != ')')
        .take(5)
        .collect();
    if compact.is_empty() {
        "Mouse".to_string()
    } else {
        compact
    }
}

/// Concise 2-character ASCII tag used on multi-device tray icons to tell mice apart at 16x16.
pub fn tray_device_tag(display_name: &str, custom_short: Option<&str>) -> [char; 2] {
    let short = short_taskbar_name(display_name, custom_short);
    match short.as_str() {
        "TenZ2" => ['T', '2'],
        "TenZ" => ['T', 'Z'],
        "X2H" => ['X', 'H'],
        "X2N" => ['X', 'N'],
        "X2F" => ['X', 'F'],
        "X2CL2" => ['X', '2'],
        "Xlite" => ['X', 'L'],
        "F1V2" => ['F', '2'],
        "F1V3" => ['F', '3'],
        "BXv2" => ['B', '2'],
        "BMPro" => ['B', 'P'],
        "BMini" => ['B', 'M'],
        "BXPro" => ['X', 'P'],
        "BXMax" => ['B', 'X'],
        "BX4K" => ['B', '4'],
        "Beast" => ['B', 'X'],
        "BstG" => ['B', 'G'],
        "Miao" => ['M', 'I'],
        "Sword" => ['S', 'W'],
        "Strid" => ['S', 'T'],
        "Ying" => ['Y', 'I'],
        "HuanM" => ['H', 'M'],
        "Huan" => ['H', 'U'],
        "VGNF1" => ['V', '1'],
        "MadR" => ['M', 'R'],
        "ULX" => ['U', 'X'],
        "SLX" => ['S', 'X'],
        "Hrp2" => ['H', '2'],
        "HrpM" => ['H', 'M'],
        "OP1w" => ['O', '1'],
        "OP1we" => ['O', 'E'],
        "XM2w" => ['X', '2'],
        "XM2we" => ['X', 'E'],
        "NP1V3" => ['N', '3'],
        "NP1V2" => ['N', '2'],
        "SraV2" => ['S', '2'],
        "SraV3" => ['S', '3'],
        "TEN" => ['T', 'N'],
        _ => {
            let mut chars = short
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_uppercase());
            let c0 = chars.next().unwrap_or('M');
            let c1 = chars.next().unwrap_or(' ');
            [c0, c1]
        }
    }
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

        // 6. WLmouse family (mainstream Feature 0 + Gen.1 4K read-only)
        assert_eq!(
            lookup_device(0x36A7, 0xA883).unwrap().protocol,
            ProtocolKind::Wlmouse
        );
        assert_eq!(
            lookup_device(0x36A7, 0xA856).unwrap().default_sensor,
            SensorKind::Wlmouse50k
        );
        assert_eq!(
            lookup_device(0x36A7, 0xA859).unwrap().default_name,
            "WLmouse Huan M"
        );
        assert_eq!(
            lookup_device(0x36A7, 0xA887).unwrap().protocol,
            ProtocolKind::Wlmouse4k
        );
        assert_eq!(
            wlmouse_max_polling_hz(0xA882, ConnectionMode::Wireless),
            1000
        );
        assert_eq!(wlmouse_max_polling_hz(0xA857, ConnectionMode::Wired), 8000);
        assert_eq!(wlmouse_max_polling_hz(0xA884, ConnectionMode::Wired), 1000);

        // Ordinary generic USB devices are ignored
        assert!(lookup_device(0x046D, 0xC077).is_none());
    }

    #[test]
    fn parses_custom_devices_txt_and_resolves_overrides() {
        let cfg = "\u{FEFF}# comment line\n\n\
            0x3710,0x5599,compx17,Pulsar New Gen\n\
            395A,0099,scyrox64,Scyrox Future,wired\n\
            373B,1999,nordic54,ATK Future 54\n\
            3710,5504,compx17,My TenZ 2.0,wireless,TZ2\n\
            36A7,A883,wlmouse,WLmouse Beast X 8K,wireless,Beast\n\
            36A7,A887,wlmouse4k,WLmouse Beast X 4K,wireless,BX4K\n\
            invalid,line\n";
        let list = parse_custom_devices_str(cfg);
        assert_eq!(list.len(), 6);
        assert_eq!(list[0].vid, 0x3710);
        assert_eq!(list[0].pid, 0x5599);
        assert_eq!(list[0].protocol, ProtocolKind::Compx17);
        assert_eq!(list[0].connection, ConnectionMode::Wireless);
        assert_eq!(list[0].name, "Pulsar New Gen");
        assert_eq!(list[0].short_name, None);

        assert_eq!(list[1].protocol, ProtocolKind::Scyrox64);
        assert_eq!(list[1].connection, ConnectionMode::Wired);
        assert_eq!(list[2].protocol, ProtocolKind::Nordic54);
        assert_eq!(list[4].protocol, ProtocolKind::Wlmouse);
        assert_eq!(list[4].short_name.as_deref(), Some("Beast"));
        assert_eq!(list[5].protocol, ProtocolKind::Wlmouse4k);
        assert_eq!(list[5].short_name.as_deref(), Some("BX4K"));

        // Custom entry overrides built-in display name & short label for 3710:5504
        let r = resolve_device(0x3710, 0x5504, &list).unwrap();
        assert!(r.is_custom);
        assert_eq!(r.display_name, "My TenZ 2.0");
        assert_eq!(r.short_name, Some("TZ2"));
        assert_eq!(r.spec.protocol, ProtocolKind::Compx17);
        assert_eq!(short_taskbar_name(r.display_name, r.short_name), "TZ2");

        // Built-in device not in custom list still resolves from static table
        let r2 = resolve_device(0x395A, 0x000D, &list).unwrap();
        assert!(!r2.is_custom);
        assert_eq!(r2.display_name, "Scyrox V8s");
        assert_eq!(
            short_taskbar_name("Pulsar TenZ 2.0 Mini Misty Blue", None),
            "TenZ"
        );
        assert_eq!(short_taskbar_name("WLmouse Beast X V2", None), "BXv2");
        assert_eq!(short_taskbar_name("WLmouse Ying", None), "Ying");
        assert_eq!(short_taskbar_name("LAMZU Maya X", None), "MayaX");
        assert_eq!(short_taskbar_name("ZOWIE DW 4K Receiver", None), "Zowie");
        assert_eq!(short_taskbar_name("MCHOSE G3 V2", None), "G3V2");
        assert_eq!(
            short_taskbar_name("Razer DeathAdder V4 Pro CF", None),
            "DAV4"
        );
        assert_eq!(
            short_taskbar_name("Logitech PRO X SUPERLIGHT 2", None),
            "GPX2"
        );

        // Custom device parsing supports all 5 newly added protocol identifiers
        let extra = "37B0,0099,lamzu,LAMZU Future,wireless,LZF\n\
                     04A5,8099,zowie,ZOWIE Future,wireless,ZWF\n\
                     3837,4999,mchose,MCHOSE Future,wireless,MCF\n\
                     1532,00F9,razer,Razer Future,wireless,RZF\n\
                     046D,C599,logitech,Logi Future,wireless,LGF\n";
        let extra_list = parse_custom_devices_str(extra);
        assert_eq!(extra_list.len(), 5);
        assert_eq!(extra_list[0].protocol, ProtocolKind::Lamzu);
        assert_eq!(extra_list[1].protocol, ProtocolKind::Zowie);
        assert_eq!(extra_list[2].protocol, ProtocolKind::Mchose);
        assert_eq!(extra_list[3].protocol, ProtocolKind::Razer);
        assert_eq!(extra_list[4].protocol, ProtocolKind::Logitech);

        // Batch 7 brands: custom protocol IDs, short taskbar names, and 1K / read-only routing
        let batch7 = "361D,0100,finalmouse,Finalmouse ULX,wireless,ULX\n\
                      24AE,1205,rapoo,Rapoo VT9 Pro,wireless,VT9\n\
                      0B05,1ACE,asus_rog,ROG OMNI,wireless,ROG\n\
                      3367,1970,endgame_gear,EGG 4K,wireless,OP1w\n\
                      3057,2002,vaxee,VAXEE V3,wireless,NP1V3\n\
                      1915,AE1C,ninjutso,Ninjutso Sora V2,wireless,Sora2\n";
        let b7_list = parse_custom_devices_str(batch7);
        assert_eq!(b7_list.len(), 6);
        assert_eq!(b7_list[0].protocol, ProtocolKind::Finalmouse);
        assert_eq!(b7_list[1].protocol, ProtocolKind::Rapoo);
        assert_eq!(b7_list[2].protocol, ProtocolKind::AsusRog);
        assert_eq!(b7_list[3].protocol, ProtocolKind::EndgameGear);
        assert_eq!(b7_list[4].protocol, ProtocolKind::Vaxee);
        assert_eq!(b7_list[5].protocol, ProtocolKind::Ninjutso);

        assert_eq!(lookup_device(0x3554, 0xFB56).unwrap().brand, Brand::Vgn);
        assert_eq!(lookup_device(0x373B, 0x104D).unwrap().brand, Brand::Vgn);
        assert_eq!(short_taskbar_name("VXE MAD R", None), "MadR");
        assert_eq!(short_taskbar_name("Finalmouse UltralightX", None), "ULX");
        assert_eq!(short_taskbar_name("Rapoo VT9 Pro 4K", None), "VT9");
        assert_eq!(short_taskbar_name("ROG Harpe II Ace", None), "Hrp2");
        assert_eq!(short_taskbar_name("Endgame Gear OP1w 4k v2", None), "OP1w");
        assert_eq!(
            short_taskbar_name("VAXEE NP-01S V3 Wireless", None),
            "NP1V3"
        );
        assert_eq!(short_taskbar_name("Ninjutso Sora V2", None), "SraV2");
    }
}
