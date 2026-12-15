<div align="center">

# BatteryHub

**Replace hundreds of MB to GB of bloated vendor mouse software with a <1 MB pure Rust native Win32 widget.**

<p>
  <a href="https://github.com/Leonade112/battery-hub/releases"><img src="https://img.shields.io/badge/Windows-10%20%2F%2011-0078D4?style=flat-square&logo=windows11&logoColor=white" alt="Windows 10/11"></a>
  <img src="https://img.shields.io/badge/Rust-Edition%202024-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust 2024">
  <img src="https://img.shields.io/badge/Binary-~785%20KB-2EA043?style=flat-square" alt="Binary Size ~785 KB">
  <img src="https://img.shields.io/badge/RAM-~1.3--2.2%20MB-0E8A16?style=flat-square" alt="RAM ~1.3-2.2 MB">
  <img src="https://img.shields.io/badge/UI-Pure%20Win32%20%C2%B7%20Zero%20WebView-5319E7?style=flat-square" alt="Pure Win32 Zero WebView">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="License: MIT"></a>
</p>

<p>
  <a href="README.md">简体中文</a> ·
  <strong>English</strong> ·
  <a href="https://github.com/Leonade112/battery-hub/releases">Download Releases</a> ·
  <a href="https://github.com/Leonade112/battery-hub/issues">Submit <code>--probe</code> for New Mice</a>
</p>

<!-- Screenshot showcase (uncomment after placing captures under assets/screenshots/)
<p>
  <img src="assets/screenshots/taskbar_widget.png" alt="Win11 Multi-Device Taskbar Widget" width="680">
  <br>
  <img src="assets/screenshots/flyout_devices.png" alt="Fluent Details Flyout & Inline Parameter Editor" width="340">
  <img src="assets/screenshots/flyout_settings.png" alt="Built-in Preferences View" width="340">
</p>
-->

</div>

---

## Why BatteryHub?

| Metric | BatteryHub | Traditional Vendor Suites (Electron / WebView / Services) |
| :--- | :--- | :--- |
| **Footprint** | Single portable binary **~785 KB** (depends only on `windows` crate) | Typically **200 MB – 1.5 GB+** installed |
| **Resident RAM** | Measured **~1.3 – 2.2 MB** private memory, zero GDI/handle leaks; destroys Flyout & trims cold pages on close | Typically **150 MB – 600 MB+** resident |
| **Background Processes** | Single process, **zero idle background threads** | Multiple daemon services + browser helper processes |
| **Sleeping Mouse Battery** | Skips HID when idle ≥ 3 min; minimal battery-only poll **never wakes sleeping mice** | Frequent telemetry / RGB sync wakes mice and drains battery |
| **Web Driver Compatibility** | **Short-lived HID handles**, opened and closed immediately — zero lockouts | Holds vendor HID handles open, blocking web configurators |
| **Multi-Brand Desktop** | One unified widget monitoring **16 major mouse brands** simultaneously | Separate startup bloatware per brand |

---

## Key Features

### 1. Native Windows 11 Fluent Aesthetics & Effortless UX
- **Unified Dual-Row Taskbar Widget (Default)**: Docks neatly left of the Windows 11 system tray with 3 live-previewable sizes — **`Compact` (46px)**, **`Standard` (64px, with crisp `Segoe Fluent Icons` mouse glyph)**, and **`Large` (76px, bold digits + content-aligned 2px bar)**. Multi-device slot order stays fixed left-to-right even as mice enter sleep.
- **Multi-Slot Tray Icon Mode**: Up to 8 independent fixed-`GUID` tray icons (released immediately via `NIM_DELETE + DestroyIcon` on unplug/hide), with multi-device accent strips / 2-char tags and premultiplied-alpha pixel-aligned `100` rendering (zero white halo).
- **0ms Instant Dual-View Fluent Flyout**: Left-click any slot to open in **0ms** with that mouse focused at the **top**, while a one-shot background thread quietly checks all receivers for newly awakened mice. Switch in place to the built-in **Preferences view** via the 4x supersampled **`⚙`** gear button (or the flat 3-item right-click menu); driverless hardware, onboard-locked mice, and read-only sub-models display clear read-only notices, and closing on blur or `Esc` calls `DestroyWindow`, reclaims all GDI handles, and trims cold working-set pages.
- **Ultra-Lean Native Architecture**: Enumerates HID interfaces via lightweight `cfgmgr32.dll` instead of `setupapi.dll`, lazy-loads `shell32.dll` on demand in Taskbar Widget mode, and enforces strict RAII cleanup for every GDI and OS handle.

### 2. Driverless High-Frequency Parameter Editing
- **Hardware-True Precision DPI Editor**: One-click stage switching, direct numeric input, and symmetric hardware-resolution steppers — **`[-10]` `[-1]` `[Input]` `[+1]` `[+10]` `[✓]`** for native 1-DPI sensors or `±10` / `±50` for 10/50-step registers. **Hold any step button for smooth repeat (`350ms` delay / `75ms` repeat) coalesced into a single Flash-safe HID write `250ms` after release**; click `[✓]` or press `Enter` to commit and auto-collapse.
- **High-Frequency Tuning & 20K Turbo Mode**: Edit polling rate, LOD (including 11-stop `0.7–1.7 mm`), auto-sleep, debounce, Motion Sync / Angle Snapping / Ripple Control, and `20K Mode` (20,000 FPS) on verified hardware.
- **Defense-in-Depth Write Guards**: Every write runs off the UI thread with **pre-write online check → live firmware capability probing → preservation of untouched stages / split-Y / stage RGB → post-write hardware readback verification**. Driverless hardware, onboard-locked mice, and unverified sub-models strictly stay read-only.

### 3. Anti-Spike Battery Smoothing & Zero-Heap Bilingual UI
- **Unified Wired / Wireless Smoother**: Pairs official voltage curves with unified physical cache keys (`addr_xxxxxx`, paired PIDs, or Logitech `0x0003` UnitID) — plugging in USB never jumps to a fake `99%` charging voltage spike (ramps smoothly at `+1.68%/min`), unplugging enforces discharge-only float suppression, and gaps > 30 min cleanly recalibrate.
- **Zero-Allocation Bilingual Dictionary**: Auto-detects Windows UI language on first launch with real-time **`English` / `简体中文`** switching persisted in `settings.txt`.

---

## Compatibility Matrix

Backed by a zero-heap compile-time whitelist that ignores ordinary wired keyboards and office mice. **Every status strictly reflects current source-code capabilities**:

> Legend: `✅ Full Read & Write` Verified wire bytes + hardware readback · `👁️ Read-Only Battery` Safe monitoring only · `➖ Driverless Hardware` Pure driverless read-only · `🔒 Onboard Read-Only Guard` Locked read-only in onboard mode (never switches to Host)

| Brand / Series | Representative Models | VID / Protocol ID | Support Status & Safety Guardrails |
| :--- | :--- | :--- | :--- |
| **Pulsar** | TenZ 2.0, TenZ, X2H CrazyLight, X2 / Xlite / X3 / X2N, etc. | `3710` (`compx17`) | ✅ **Full Read & Write**: Shared 8K / LINK 2 dongles & wired USB; CID/MID model lookup, native `1 DPI` on 3955, `10 DPI` on XS-1 low band, 20K Mode, Bibimbap voltage smoothing |
| **Scyrox** | V8s, V6s, V12M (plus earlier V8 / V6) | `395A` (`scyrox64`)<br>`3554` (`compx17`) | ✅ **Full Read & Write**: S-Center 2.0 64B & early CompX; native `1 DPI` on both `395A` & `3554` 3955, synchronized `0x23` split X/Y, live `0x3C` ripple & 20K probes |
| **ATK** | F1 V2 series, F1 Ultimate / Extreme / Ultra Max, A9 Ultimate, Zero, F1 V3 | `373B` (`compx17` / `nordic54`) | ✅ **Verified Models R/W** / 👁️ **Unverified Sub-Models Read-Only**: CompX 17B & nRF54L15 BITMOUSE 64B (`0x72`); preserves stage RGB, safe read-only fallback |
| **WLmouse** | Beast X 8K / Mini / Pro / Max / Mini Pro / V2, Beast G, Miao, Sword X, Strider, Ying, Huan / Huan M, 1K Receiver, Beast X 4K | `36A7` (`wlmouse` / `wlmouse4k`) | ✅ **Mainstream R/W** / 👁️ **Gen.1 Beast X 4K Read-Only**: Strictly isolates 512B LCD channel (`FFFF` + `64/65B`); live `0x8C` 30K/50K detection, native `1 DPI` + 11-stop `LODMulti` + linked 20K on V2 / Huan M, `0x97` temp-DPI guard |
| **LAMZU** | Atlantis / Maya / Thorn (`3554`); Maya X, Inca 8K, Paro Aurora, Tachi, Aurora 1K/8K Receivers (`373E` / `37B0`) | `3554` (`compx17`)<br>`373E`・`37B0` (`lamzu`) | ✅ **Verified Models R/W** (`3554` / Maya X / Inca 8K / shared receivers) / 👁️ **Unverified `37B0` Models Read-Only**: Strict LAMZU-only `373E` PID whitelist (rejects non-LAMZU OEMs), excludes DFU bootloaders, enforces 1000 Hz cap on 1K receivers |
| **BenQ ZOWIE** | EC-CW (`8005`/`8006`), U2 (`8008`), DW 4K Receiver (`800A`) | `04A5` (`zowie`) | ➖ **Driverless Hardware (Read-Only Battery)**: DW/U2 dual-collection (`0xFF03`/`0xFF04`) & EC-CW millivolt polling via discharge curve + anti-spike smoothing; clearly labeled driverless in Flyout |
| **MCHOSE** | L7 / M7 / A7 / K7 Ultra (`5253`/`3837`/`41E4`); A5 Gen1 (`2023`); A7/K7/L7/M7 V2/V3 (`3837` M HUB); G3 V2 (`3837:4245`/`418C`) | `5253`・`3837`・`41E4`・`2023` (`mchose`) | ✅ **L7/M7/A7/K7 Feature-Invert R/W** / 👁️ **A5 Gen1, M HUB V3+ & G3 V2 Strictly Read-Only**: Intercepts uncharged `0%` offline false readings as sleeping; G3 V2 is strictly isolated and never sent L7/A7 frames |
| **Razer** | Viper V2/V3 Pro, Viper V3 HyperSpeed, DeathAdder V3/V4 Pro, Basilisk V3 Pro, Naga V2 Pro, Orochi V2, Cobra Pro, etc. | `1532` (`razer`) | ✅ **Verified Models R/W** (DPI / sleep / legacy `125/500/1000 Hz` only) / 👁️ **Other Models & HyperPolling 8K Read-Only**: 91B Feature + byte-88 XOR CRC, single-interface anti-fanout (`MI_00` preferred, supports `MI_03` e.g. DeathAdder V4 Pro), `0x01` busy & `0x04`/0% sleep guard |
| **Logitech** | Lightspeed / Logi Bolt / Unifying Receivers (slots 1..6) & wired USB G Pro X Superlight 1/2, G502 X, etc. | `046D` (`logitech`) | 🔒 **Onboard Read-Only Guard** / ✅ **Host Session R/W**: Pairs `0xFF00:1/2` (7B/20B) channels & filters out keyboards; unified wired/wireless `0x0003` UnitID key with sleeping slot preservation; `0x1004 → 0x1001 → 0x1000` battery fallback; **locks writes read-only when `0x8100` Onboard Mode is active (never switches to Host)** |
| **VGN / VXE** | VXE R1 / Pro / Max / SE+, VGN Dragonfly F1 / F1 SE / F1 4K, VXE MAD R, VGN F2 / Y2 series | `3554`・`373B`・`391D` (`compx17` / `nordic54`) | ✅ **Verified CompX Models R/W** / 👁️ **`391D` & NK `Nordic54` Models Read-Only**: Zero new protocols (reuses CompX17/Nordic54); enforces strict 1000 Hz cap on 1K receivers (`F503`/`F58E`/`1085`/`FB50`/`104D`) |
| **Finalmouse** | UltralightX (`0100`/`0102`), Starlight X (`0300`/`0301`/`0310`/`0311`) | `361D` (`finalmouse`) | ✅ **ULX R/W** (1-DPI step / 500–8000 Hz polling / Motion Sync / LOD) / 👁️ **Starlight X Read-Only**: `mV` voltage mapped via xpanel discharge curve into smoother; unified `0x0100` receiver/charging key & 64/65B report adaptation |
| **Rapoo** | VT9 Pro / 4K / Air / V2, VT3 / Pro / Max / V2 / VT3SE, VT7 / Max, VT1 / VT0 / MT760, etc. | `24AE` (`rapoo`) | 👁️ **Read-Only Battery & Telemetry**: 4 strictly isolated branches (`0xBA` config read + `0x2A` Feature, non-blocking `≤160ms` passive `BB B0` 7B & `0x07` 19B listeners, VT3SE trigger); intercepts `0%` & VT7 `1%` boot placeholders |
| **ASUS ROG / TUF** | Harpe Ace Mini / Aim Lab / Extreme, Harpe II Ace (`1AD0`), Gladius III Aimpoint, Keris II, OMNI Receiver (`1ACE`), Chakram, etc. | `0B05` (`asus_rog`) | ✅ **Verified Standard Models R/W** (Harpe Ace Mini / Aim Lab / Gladius III Aimpoint: RGB-preserving DPI, ≤1000 Hz polling, `50 03` save + readback) / 👁️ **SpeedNova 8K (`1AD0`) & Legacy 25%-Step Models Read-Only**: OMNI pair list filters out ROG keyboards |
| **Endgame Gear** | Gen 1 WE series (XM2we / OP1we); Gen 2 4K series (OP1w 4K / XM2w 4K V1 & V2 on shared `1970` dongle) | `3367` (`endgame_gear`) | ✅ **Gen 1 WE R/W** (`FF02:0002` `0x08`/`0x07` EEPROM: DPI / polling / LOD) / 👁️ **Gen 2 4K Dongle Read-Only**: Strictly isolates shared PID `1970` by HID Collection; never sends `0x0F` wake probe when sleeping (`0x08`/`0x11`) |
| **VAXEE** | Gen 1 Driverless (XE / NP-01S / Outset AX / NP-01 / XE-S / E1); Gen 2 WebHID (NP-01S V2·V3 / XE V2 / NP-01(S) Ergo) | `3057` (`vaxee`) | ➖ **Gen 1 (`≤1010`) Driverless Read-Only** / ✅ **Gen 2 WebHID (`1011..1015`) R/W**: `0xA5` battery/charging + `0x0A` mouse PID unified key; verified DPI / polling / LOD / debounce writes with readback |
| **Ninjutso** | Sora V2 (`1915` 1K/8K/wired), Sora V3 (`093A:EB02/E010`), TEN / TEN Air (`093A:EB01/E020/EA01`) | `1915`・`093A` (`ninjutso`) | 👁️ **Read-Only Battery**: Strict PID whitelist + Collection verification prevents matching generic `1915`/`093A` OEM mice; mixed FeatureReportByteLength padding, Sora V2 `0⇒100%`, and 8K checksum |

---

## Quick Start

1. Download the standalone `battery_hub.exe` from [Releases](https://github.com/Leonade112/battery-hub/releases) and place it in a permanent folder (e.g., `C:\Tools\BatteryHub\battery_hub.exe`).
2. **Double-click as a standard desktop user** (do **not** launch as Administrator — Windows UIPI prevents elevated processes from interacting properly with the standard-privilege `explorer.exe` taskbar).
3. **Left-click** the taskbar micro-capsule or tray icon to open the details flyout and tune settings; click the footer **`⚙`** gear button or **right-click → Preferences** to customize widget size, display mode, language, or startup launch.

---

## Advanced Documentation & Tooling

<details>
<summary><strong>📌 Zero-Compile Device Extension (<code>custom_devices.txt</code>)</strong></summary>

If a new mouse or dongle revision reuses a supported protocol (`compx17` | `scyrox64` | `nordic54` | `wlmouse` | `wlmouse4k` | `lamzu` | `zowie` | `mchose` | `razer` | `logitech` | `finalmouse` | `rapoo` | `asus_rog` | `endgame_gear` | `vaxee` | `ninjutso`), or if you want custom display names and taskbar short labels, **no recompilation is required**:

1. Run `.\battery_hub.exe --probe` to inspect the device's `VID`, `PID`, and HID channel signature.
2. Create a UTF-8 plain-text file `custom_devices.txt` next to `battery_hub.exe`:

```text
# Format: VID,PID,protocol_id,display_name[,wired|wireless[,taskbar_short_name]]
# - VID / PID in hex (optional 0x prefix)
# - 5th column optional (defaults to wireless); 6th column short label (<= 5 chars) optional

0x3710,0x5599,compx17,Pulsar New Gen Wireless
395A,0099,scyrox64,Scyrox Future Wired,wired,V8s
373B,1999,nordic54,ATK Future nRF54,wireless,F1V3
36A7,A899,wlmouse,WLmouse Future 8K,wireless,Beast
37B0,0099,lamzu,LAMZU Future 8K,wireless,Lamzu
04A5,8099,zowie,ZOWIE Future Wireless,wireless,Zowie
3837,4999,mchose,MCHOSE Future,wireless,MCH
1532,00F9,razer,Razer Future,wireless,Razer
046D,C599,logitech,Logitech Receiver,wireless,Logi
361D,0100,finalmouse,Finalmouse ULX,wireless,ULX
24AE,1205,rapoo,Rapoo VT9 Pro,wireless,VT9
0B05,1ACE,asus_rog,ROG OMNI Mouse,wireless,ROG
3367,1970,endgame_gear,EGG 4K Mouse,wireless,OP1w
3057,2002,vaxee,VAXEE V3,wireless,NP1V3
1915,AE1C,ninjutso,Ninjutso Sora V2,wireless,SraV2

# Override built-in display name & taskbar short label:
3710,5504,compx17,Pulsar TenZ 2.0 Mini,wireless,TenZ
```

3. Save and click **Right-Click → Refresh Now** to reload immediately. Plain-text `settings.txt` and `battery_cache.txt` live next to the executable (falling back to `%LOCALAPPDATA%\battery_hub\` if read-only).

</details>

<details>
<summary><strong>🛠️ CLI Diagnostics, Raw Capture & Dry-Run Verification</strong></summary>

```powershell
# Scan custom UsagePage (0xFF00~0xFFFF) and target vendor HID interfaces (add --all for every HID collection)
.\battery_hub.exe --probe

# One-shot read of all whitelisted & custom mice (add --raw for full hex frames & byte decoding)
.\battery_hub.exe --once
.\battery_hub.exe --once --raw

# Dry-run write planner: prints exact TX wire frames & checksums without sending anything
# Supports --sensor 3955|x2h|scyrox3955|scyrox64|atk|nordic54|wlmouse|wlmouse_v2|lamzu|zowie|mchose|razer|logitech|logitech_onboard|vgn|finalmouse|rapoo|asus|egg_we|egg_4k|vaxee|vaxee_gen1|ninjutso
.\battery_hub.exe --set-dry-run --sensor scyrox64 dpi=783 polling=4000 lod=1.2
.\battery_hub.exe --set-dry-run --sensor wlmouse_v2 dpi=783 polling=8000 turbo=on
.\battery_hub.exe --set-dry-run --sensor finalmouse dpi=1600 polling=4000 lod=1.0
.\battery_hub.exe --set-dry-run --sensor asus dpi=1600 polling=1000
.\battery_hub.exe --set-dry-run --sensor vaxee dpi=1600 polling=4000 debounce=2

# Live write verification: sends one write and traces TX/RX ACK latency + hardware readback
.\battery_hub.exe --verify-write stage=2

# Memory working set, private commit, and GDI / USER / OS handle lifecycle diagnostics (including 10x Flyout open/close stress cycles)
.\battery_hub.exe --mem-diag

# Tray / taskbar widget self-diagnostics & CLI help
.\battery_hub.exe --tray-diag
.\battery_hub.exe --help
```

</details>

<details>
<summary><strong>🧱 Building from Source (Windows 10/11 + Rust Edition 2024)</strong></summary>

Prerequisites: Windows 10/11, Rust stable toolchain (Edition 2024), MSVC Build Tools, and Windows 10/11 SDK (including `rc.exe`, automatically located by `build.rs` to embed `assets/app.rc` icons, PerMonitorV2 manifest, and version metadata).

```powershell
# Format check, zero-warning Clippy lint, and all 84 unit tests
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# Build size-optimized Release executable (opt-level = "z" + LTO + strip, ~785 KB single binary)
cargo build --release --locked
```

</details>

---

## Acknowledgements & References

Protocol specifications, HID report structures, battery discharge curves, and device VID/PID catalogs were researched using the following public community projects and documentation (all Rust code in BatteryHub is an independent clean-room native implementation):

- [OpenMouse Project](https://github.com/OpenMouse-Project) — Multi-brand HID protocol specifications, packet layouts, and VID/PID catalog reference
- [ferloom/Wireless-Device-Battery-Monitor](https://github.com/ferloom/Wireless-Device-Battery-Monitor) — Lightweight Windows wireless battery monitoring ideas and ZOWIE / MCHOSE / Razer / Logitech packet format reference
- [Fan4Metal/mouse_tray](https://github.com/Fan4Metal/mouse_tray) — Nordic nRF54L15 (`0x72`) battery query format reference
- [zzy6-a/ScyroxTray](https://github.com/zzy6-a/ScyroxTray) — Scyrox S-Center 2.0 64-byte HID frame format reference
- [djnawara/mouse-gauge](https://github.com/djnawara/mouse-gauge) — WLmouse Feature 0 battery status code reference
- [OpenRazer](https://github.com/openrazer/openrazer) — Razer 90-byte HID Feature Report specification and device ID catalog reference

---

## License

This project is open-sourced under the **[MIT License](LICENSE)**.
