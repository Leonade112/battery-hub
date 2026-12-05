# BatteryHub

[简体中文](README.md) | **English**

> A personal utility built by the author, currently focused on the wireless mice the author personally uses.

An ultra-lightweight Windows wireless mouse battery and driver-parameter monitor written in **pure Rust + native Win32 API (depending only on the `windows` crate)**, with zero WebView, Electron, Qt, or JSON serialization dependencies.

- **Ultra-Lightweight**: Single portable executable (`dist/battery_hub.exe`) at only **~323 KB**, with measured resident desktop memory usage around **1.1–1.5 MB**.
- **Zero Extra Battery Drain**: Silently polls every 10 minutes by default; automatically skips HID communication when the system has been idle for ≥ 3 minutes (`GetLastInputInfo`) so sleeping mice are never woken up; background polls only send the minimal battery query packet.
- **Zero Driver Conflicts**: Every read opens a short-lived HID handle and closes it immediately afterward, staying 100% compatible with official web drivers (`bbb.pulsar.gg`, S-Center, ATK Hub) without hogging the interface.
- **Native Windows 11 Experience**: Transparent Fluent taskbar widget `[🖱️ 86%]` next to the system tray (4× supersampled rendering, adaptive to light/dark taskbar themes and per-monitor DPI) + classic single-slot numeric tray icon mode; left-click lazy-loads a Fluent details flyout card that is immediately destroyed on focus loss or `Esc`, reclaiming all GDI resources.

---

## Built-in Supported Devices

Uses a compile-time static whitelist with zero heap residency, works out of the box, and automatically ignores standard wired keyboards and mice:

| Brand / Series | Representative Models | VID / Protocol | Notes |
| :--- | :--- | :--- | :--- |
| **Pulsar** | TenZ 2.0, TenZ, X2H CrazyLight, X2 / Xlite / X3 / X2N, etc. | `3710` (`compx17`) | Supports shared 8K / LINK 2 dongles and wired charging mode; identifies exact model via CID/MID and uses the official Bibimbap voltage curve with anti-spike rate-limited smoothing |
| **Scyrox** | V8s, V6s, V12M (plus earlier V8 / V6) | `395A` (`scyrox64`) / `3554` (`compx17`) | Compatible with S-Center 2.0 64-byte protocol and earlier CompX revisions; automatically identifies paired dongle models |
| **ATK** | F1 V2 series, F1 Ultimate / Extreme / Ultra Max, A9 Ultimate, Zero, F1 V3 | `373B` (`compx17` / `nordic54`) | Covers both CompX 17-byte and Nordic nRF54L15 64-byte (`0x72`) platforms |

---

## Usage

### 1. Desktop Resident Mode (Recommended)

Simply double-click the standalone `dist/battery_hub.exe` (Release builds use the Windows GUI subsystem with no console window flash):

- **Taskbar Widget (Default)**: Automatically docks to the left of the Windows 11 system tray, displaying a crisp mouse icon, battery percentage, and bottom micro progress bar (red when ≤ 20%, green while charging, soft gray while sleeping). Automatically falls back to the numeric system tray icon if taskbar docking is unavailable.
- **Left-Click Widget / Tray Icon**: Lazy-loads the Windows 11 Fluent details flyout card and fetches live driver parameters on demand for online mice (current DPI and all stages, polling rate, LOD, auto-sleep timer, debounce, Motion Sync, Angle Snapping, Ripple Control, and mouse/dongle firmware versions). Sleeping mice are never woken up and cleanly show their last cached percentage. Left-click again, click outside, or press `Esc` to immediately destroy the card.
- **Right-Click Widget / Tray Icon**:
  - **Refresh Now** (`立即刷新`): Manually triggers a full device battery poll and reloads `custom_devices.txt` from the executable directory.
  - **Display Mode** (`显示模式`): Switch on the fly between `Taskbar Widget [🖱️ 86%]` and `System Tray Numeric Icon Only`.
  - **Polling Interval** (`轮询间隔`): Choose between `5 min`, `10 min` (default), and `15 min`.
  - **Launch at Startup** (`开机自启`): Adds or removes `BatteryHub` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
  - **Exit** (`退出`): Cleanly releases all windows and resources and exits.

### 2. Command-Line Mode (CLI)

Debugging and one-shot inspection subcommands can be invoked directly from PowerShell or a terminal:

```powershell
# Scan custom UsagePage (0xFF00~0xFFFF) and target vendor HID interfaces (add --all to list everything)
.\battery_hub.exe --probe

# Perform a single read of all whitelisted & custom mice with driver parameters (add --raw for raw hex & byte-by-byte decoding)
.\battery_hub.exe --once
.\battery_hub.exe --once --raw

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
   By default, the app stores minimal plain-text files `settings.txt` (preferences) and `battery_cache.txt` (battery smoothing cache) next to the executable, automatically falling back to `%LOCALAPPDATA%\battery_hub\` if the directory is not writable.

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

3. Save the file, then right-click the widget or tray icon and click **Refresh Now** (`立即刷新`)—changes take effect immediately without restarting.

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
# Format check, lint, and full unit test suite
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test

# Build size-optimized Release executable (opt-level = "z" + LTO + strip)
cargo build --release
```

---

## Acknowledgements & References

This project referenced the following open-source projects and community documentation for HID protocol parsing and device catalog verification:

- [Wireless-Device-Battery-Monitor (BatteryHub)](https://github.com/ferloom/Wireless-Device-Battery-Monitor) (GPL-3.0) — Lightweight Windows wireless device battery monitoring design and CompX / ATK protocol reference
- [Fan4Metal/mouse_tray](https://github.com/Fan4Metal/mouse_tray) (GPL-3.0) — Nordic nRF54L15 (`0x72`) battery query protocol reference
- [zzy6-a/ScyroxTray](https://github.com/zzy6-a/ScyroxTray) — Scyrox S-Center 2.0 64-byte HID protocol reference
- [OpenMouse Project](https://github.com/OpenMouse-Project) — Pulsar / ATK device catalog and CompX protocol parameter reference

---

## License

This project is open-sourced under the [GNU General Public License v3.0 (GPL-3.0)](LICENSE).
