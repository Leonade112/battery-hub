# BatteryHub

[简体中文](README.md) | **English**

An ultra-lightweight Windows wireless mouse battery and driver-parameter monitor written in **pure Rust + native Win32 API (depending only on the `windows` crate)**, with zero WebView, Electron, Qt, or JSON serialization dependencies.

- **Ultra-Lightweight**: Single portable executable (`battery_hub.exe`) at only **~487 KB**, with measured resident desktop memory usage around **1.1–1.5 MB** and zero idle background threads.
- **Quick High-Frequency Parameter Editing (All 3 Protocols)**: Full read & verified write support across **`Compx17`, `Scyrox64`, and `Nordic54`** (covering Pulsar TenZ 2.0, X2H CrazyLight, Scyrox V8s / V6s, ATK F1 V2 across wired and wireless batches): **DPI stage switching, hardware-native `±1 / ±10 / ±50` hold-to-repeat debounced stepping & direct input, polling rate, LOD (including 11-stop `0.7–1.7 mm`), auto-sleep, debounce, and sensor toggles** (Motion Sync / Angle Snapping / Ripple Control). Every write runs off the UI thread on a one-shot ephemeral worker thread with pre-write wireless online checks, unsupported-feature probe protection (e.g., Scyrox `0x3C` ripple probe), untouched stage & RGB color preservation, and post-write hardware readback verification—never disturbing the battery smoothing cache.
- **Zero Extra Battery Drain**: Silently polls every 10 minutes by default; automatically skips HID communication when the system has been idle for ≥ 3 minutes (`GetLastInputInfo`) so sleeping mice are never woken up; background polls only send the minimal battery query packet.
- **Anti-Spike Battery Smoothing**: Uses the official Bibimbap voltage curve paired with a unified wired/wireless smoothing state machine—wired USB and 2.4G dongle endpoints automatically share one physical mouse cache key (`addr_xxxxxx` or same-brand wireless sibling key), so plugging in a charging cable (even after an idle-skip gap) never jumps to a fake `99%` terminal voltage and instead ramps smoothly from the pre-charge level at `+1.68%/min`, while unplugging suppresses post-charge float voltage ("discharge-only" on battery).
- **Zero Driver Conflicts**: Every read/write opens a short-lived HID handle and closes it immediately afterward, staying 100% compatible with official web drivers (`bbb.pulsar.gg`, S-Center, ATK Hub) without hogging the interface.
- **Native Windows 11 Experience**: Transparent Fluent taskbar widget `[🖱️ 86%]` next to the system tray (4× supersampled rendering, adaptive to light/dark taskbar themes and per-monitor DPI) + classic single-slot numeric tray icon mode; left-click lazy-loads a Fluent details flyout card featuring segmented CJK/Latin baseline-aligned typography and borderless inline accordion editors, immediately destroyed on focus loss or `Esc` to reclaim all GDI resources.
- **Real-Time Bilingual UI (ZH / EN)**: Built-in zero-allocation Chinese/English dictionary that auto-detects your Windows UI language on first launch (Chinese locales default to Simplified Chinese; all other locales default to English), with synchronized instant switching via the flyout footer **`English` / `简体中文`** button or the right-click **`Language / 语言`** menu, persisted in `settings.txt` (`language=zh|en`).

---

## Built-in Supported Devices

Uses a compile-time static whitelist with zero heap residency, works out of the box, and automatically ignores standard wired keyboards and mice:

| Brand / Series | Representative Models | VID / Protocol | Notes |
| :--- | :--- | :--- | :--- |
| **Pulsar** | TenZ 2.0, TenZ, X2H CrazyLight, X2 / Xlite / X3 / X2N, etc. | `3710` (`compx17`) | Shared 8K / LINK 2 dongles & wired mode; exact CID/MID model lookup, full 7-param quick editing (native `1 DPI` on 3955 / `10 DPI` on XS-1 low band), official Bibimbap voltage curve with anti-spike smoothing |
| **Scyrox** | V8s, V6s, V12M (plus earlier V8 / V6) | `395A` (`scyrox64`) / `3554` (`compx17`) | S-Center 2.0 64B & earlier CompX revisions; full 7-param quick editing (native `1 DPI` on both `395A` & `3554` 3955, synchronized `0x23` split X/Y, live `0x3C` ripple probe guard) |
| **ATK** | F1 V2 series, F1 Ultimate / Extreme / Ultra Max, A9 Ultimate, Zero, F1 V3 | `373B` (`compx17` / `nordic54`) | Covers both CompX 17B and Nordic nRF54L15 BITMOUSE 64B (`0x72`); full parameter read & verified write (`1 DPI` on PAW3955Master, `10 DPI` segmented steps on Ultra / BITMOUSE with stage RGB preservation; unverified sub-models stay safely read-only) |

---

## Usage

### 1. Desktop Resident Mode (Recommended)

Simply double-click the standalone `dist/battery_hub.exe` (Release builds use the Windows GUI subsystem with no console window flash):

- **Taskbar Widget (Default)**: Automatically docks to the left of the Windows 11 system tray, displaying a crisp mouse icon, battery percentage, and bottom micro progress bar (red when ≤ 20%, green while charging, soft gray while sleeping). Automatically falls back to the numeric system tray icon if taskbar docking is unavailable.
- **Left-Click Widget / Tray Icon**: Lazy-loads the Windows 11 Fluent details flyout card and fetches live driver parameters on demand for online mice (current DPI and all stages, polling rate, LOD, auto-sleep timer, debounce, Motion Sync, Angle Snapping, Ripple Control, and mouse/dongle firmware versions). Click any editable parameter cell to expand a borderless Fluent inline drawer:
  - **Precision DPI Editor**: One-click stage switching, direct numeric input, and symmetric hardware-resolution steppers—**`[-10]` `[-1]` `[Input]` `[+1]` `[+10]` `[✓]`** for native 1-DPI sensors or `±10` / `±50` for 10/50-step registers. **Holding any step button repeats smoothly (`350ms` initial delay / `75ms` repeat) and coalesces into a single flash-safe HID write `250ms` after release**; clicking `[✓]` or pressing `Enter` commits immediately and auto-collapses the editor.
  - **Other High-Frequency Settings**: Polling rate, LOD (compact 2-row 11-stop grid), auto-sleep, debounce, and sensor toggles execute on a one-shot background thread with live hardware readback and instant `Applying…` / `Saved` footer feedback. Sleeping mice are never woken up and cleanly display their last cached percentage.
  - The footer also includes live **`English` / `简体中文`** and **`Refresh`** buttons; left-click again, click outside, or press `Esc` to destroy the card.
- **Right-Click Widget / Tray Icon**:
  - **Refresh Now**: Manually triggers a full device battery poll and reloads `custom_devices.txt` from the executable directory.
  - **Display Mode >**: Submenu to switch on the fly between `Taskbar Widget` and `Tray Icon Only`.
  - **Polling Interval >**: Submenu to choose between `5 min`, `10 min` (default), and `15 min`.
  - **Language / 语言 >**: Submenu to switch live between `简体中文` and `English` (updates the flyout, tray tooltip, context menu, and CLI output immediately).
  - **Launch at Startup**: Adds or removes `BatteryHub` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
  - **Exit**: Cleanly releases all windows and resources and exits.

### 2. Command-Line Mode (CLI)

Debugging, one-shot inspection, and write-verification subcommands can be invoked directly from PowerShell or a terminal:

```powershell
# Scan custom UsagePage (0xFF00~0xFFFF) and target vendor HID interfaces (add --all to list everything)
.\battery_hub.exe --probe

# Perform a single read of all whitelisted & custom mice with driver parameters (add --raw for raw hex & byte-by-byte decoding)
.\battery_hub.exe --once
.\battery_hub.exe --once --raw

# Dry-run write verification: print exact planned hex frames & checksums without sending (supports --sensor 3955|x2h|scyrox3955|scyrox64|atk|nordic54)
.\battery_hub.exe --set-dry-run --sensor scyrox64 dpi=783 polling=4000 lod=1.2
.\battery_hub.exe --set-dry-run --sensor nordic54 stage=3 dpi=810 sleep=300

# Live hardware write trace: execute one write and print TX/RX ACK latency + hardware readback verification
.\battery_hub.exe --verify-write stage=2

# Run tray and taskbar widget self-diagnostics
.\battery_hub.exe --tray-diag

# Show CLI help
.\battery_hub.exe --help
```

---

## Important Notes

1. **Always run the GUI as a standard desktop user (do NOT run as Administrator)**
   Double-click the executable or launch it from a non-elevated terminal—**do not** start the desktop widget from an elevated ("Run as Administrator") PowerShell window. Due to Windows UIPI (User Interface Privilege Isolation), an elevated process cannot properly interact with the standard-privilege `explorer.exe` taskbar and mouse messages.
2. **Move the executable to a permanent folder before enabling "Launch at Startup"**
   `battery_hub.exe` is a completely self-contained portable binary, and enabling `Launch at Startup` records the absolute path of the running `.exe`. Copy it to a permanent directory first (for example, `C:\Tools\BatteryHub\battery_hub.exe`) before enabling startup, so moving or clearing your Downloads folder won't break auto-launch.
   By default, the app stores minimal plain-text files `settings.txt` (persisting `display_mode`, `poll_interval_mins`, and `language=zh|en`) and `battery_cache.txt` (unified wired/wireless battery smoothing cache tracking level, timestamps, and charging state) next to the executable, automatically falling back to `%LOCALAPPDATA%\battery_hub\` if the directory is not writable.

---

## Adding Support for More Mice

### Option 1: Zero-Compile External Extension (`custom_devices.txt`)

If a new mouse or receiver revision reuses one of the supported protocols (`compx17`, `scyrox64`, `nordic54`), or if you want to customize a built-in device's display name, **no recompilation is required**:

1. Plug in the mouse or dongle and run `.\battery_hub.exe --probe` to inspect its `VID`, `PID`, and vendor HID channel signature:
   - `FF02:0002` with `In=17 Out=17` → `compx17`
   - `FF00:0002` with `In=64 Out=64` → `scyrox64`
   - `FF05:0001` with `In=64 Out=64` → `nordic54`
2. Create a UTF-8 plain-text file named `custom_devices.txt` in the same directory as `battery_hub.exe`, with one entry per line:

```text
# Format: VID,PID,protocol_id,display_name[,wired|wireless]
# - VID / PID in hexadecimal (with or without 0x prefix)
# - protocol_id: compx17 | scyrox64 | nordic54
# - 5th column (connection mode) is optional and defaults to wireless

0x3710,0x5599,compx17,Pulsar New Gen Wireless
395A,0099,scyrox64,Scyrox Future Wired,wired
373B,1999,nordic54,ATK Future nRF54,wireless

# You can also override the display name of a built-in whitelisted device:
3710,5504,compx17,Pulsar TenZ 2.0 Mini
```

3. Save the file, then right-click the widget or tray icon and click **Refresh Now**—changes take effect immediately without restarting.

### Option 2: Adding a New Proprietary Protocol in Source (`src/protocol/`)

Integrating a brand-new proprietary HID protocol takes 4 steps while preserving zero JSON dependencies and minimal memory usage:

1. **Register the protocol and device table (`src/registry.rs`)**: Add a variant to `ProtocolKind` and append `(VID, PID)` entries to the compile-time `const KNOWN_DEVICES` table (and register its protocol ID in `parse_protocol_id` if you want `custom_devices.txt` support).
2. **Implement the protocol module (`src/protocol/<new_proto>.rs`)**: Split cleanly into two read-only entry points that open a short-lived `HidHandle` and automatically close it on `Drop`:
   - `read_battery(coll, spec) -> Result<BatteryInfo, ProtocolError>`: Sends only the minimal battery/online query for low-power background polling.
   - `read_driver_info(coll, spec) -> Result<DriverInfo, ProtocolError>`: Reads DPI, polling rate, LOD, firmware, etc., invoked on demand when opening the Flyout or running `--once`.
3. **Wire up protocol dispatch (`src/protocol/mod.rs`)**: Constrain the new protocol's `usage_page`, `usage`, and report lengths in `collection_matches`, and dispatch in `read_battery` / `read_driver_info`.
4. **Verify and build**: Add protocol frame-parsing unit tests, then run `cargo test` and `cargo build --release`.

---

## Building from Source

Prerequisites: Windows 10/11, Rust toolchain (Edition 2024), MSVC Build Tools, and Windows 10/11 SDK (including `rc.exe`, which `build.rs` locates automatically to compile and embed the multi-size `.ico` icon, PerMonitorV2 + Common-Controls v6 manifest, and version metadata from `assets/app.rc` with zero third-party build dependencies).

```powershell
# Format check, lint, and full unit test suite (50 tests covering 3-protocol read/write codecs, hardware DPI step alignment, smoothing state machine, wired/wireless key alignment, bilingual i18n, and 96/144 DPI Fluent layout)
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# Build size-optimized Release executable (opt-level = "z" + LTO + strip, ~487 KB single binary)
cargo build --release --locked
```

---

## Acknowledgements & References

This project referenced the following open-source projects and community documentation for HID protocol parsing and device catalog verification:

- [Wireless-Device-Battery-Monitor (BatteryHub)](https://github.com/ferloom/Wireless-Device-Battery-Monitor) (GPL-3.0) — Lightweight Windows wireless device battery monitoring design and CompX / ATK protocol reference
- [Fan4Metal/mouse_tray](https://github.com/Fan4Metal/mouse_tray) (GPL-3.0) — Nordic nRF54L15 (`0x72`) battery query protocol reference
- [zzy6-a/ScyroxTray](https://github.com/zzy6-a/ScyroxTray) — Scyrox S-Center 2.0 64-byte HID protocol reference
- [OpenMouse Project](https://github.com/OpenMouse-Project) — Pulsar / ATK / Scyrox device catalog and CompX / BITMOUSE protocol reference

---

## License

This project is open-sourced under the [GNU General Public License v3.0 (GPL-3.0)](LICENSE).
