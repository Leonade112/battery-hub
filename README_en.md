# BatteryHub

[简体中文](README.md) | **English**

An ultra-lightweight Windows wireless mouse battery and driver-parameter monitor written in **pure Rust + native Win32 API (depending only on the `windows` crate)**, with zero WebView, Electron, Qt, or JSON serialization dependencies.

- **Ultra-Lightweight**: Single portable executable (`battery_hub.exe`) at only **~583 KB**, with measured resident desktop memory usage around **1.5–2.3 MB** and zero idle background threads.
- **Quick High-Frequency Parameter Editing (All 4 Protocols)**: Full read & verified write support across **`Compx17`, `Scyrox64`, `Nordic54`, and `Wlmouse`** (covering Pulsar, Scyrox, ATK, and mainstream WLmouse wired/wireless models, plus read-only monitoring for Gen.1 WLmouse Beast X 4K): **DPI stage switching, hardware-native `±1 / ±10 / ±50` hold-to-repeat debounced stepping & direct input, polling rate, LOD (including 11-stop `0.7–1.7 mm` / `LODMulti`), auto-sleep, debounce, and sensor toggles** (Motion Sync / Angle Snapping / Ripple Control). Every write runs off the UI thread on a one-shot ephemeral worker thread with pre-write wireless online checks, unsupported-feature probe protection (e.g., Scyrox `0x3C` ripple probe, WLmouse Huan/Huan M `0x97` temporary DPI read-only lock, strict 512B LCD channel isolation), untouched stage / split-Y / RGB preservation, and post-write hardware readback verification—never disturbing the battery smoothing cache.
- **Zero Extra Battery Drain**: Silently polls every 10 minutes by default; automatically skips HID communication when the system has been idle for ≥ 3 minutes (`GetLastInputInfo`) so sleeping mice are never woken up (including WLmouse `0xA0` sleep state); background polls only send the minimal battery query packet.
- **Anti-Spike Battery Smoothing**: Uses the official Bibimbap voltage curve paired with a unified wired/wireless smoothing state machine—wired USB and 2.4G dongle endpoints automatically share one physical mouse cache key (`addr_xxxxxx`, paired WLmouse PID, or same-brand wireless sibling key), so plugging in a charging cable (even after an idle-skip gap) never jumps to a fake `99%` terminal voltage and instead ramps smoothly from the pre-charge level at `+1.68%/min`, while unplugging suppresses post-charge float voltage ("discharge-only" on battery).
- **Zero Driver Conflicts**: Every read/write opens a short-lived HID handle and closes it immediately afterward, staying 100% compatible with official web drivers (`bbb.pulsar.gg`, S-Center, ATK Hub, `gm.wlmouse.gg`) without hogging the interface.
- **Native Multi-Device Windows 11 Experience**:
  - **Taskbar Widget Mode (Default)**: Supports live-previewing 3 **`Widget Size`** tiers inside Preferences—`Compact` (46px pure dual-row text), `Standard` (64px default, Fluent left mouse icon + right dual-row micro-card), and `Large` (76px larger icon, bold percentage, and content-aligned 2px bar)—with stable left-to-right device order that never shuffles when a mouse sleeps, per-slot hover highlights, individual tooltips, and a `Show Sleeping Devices` toggle.
  - **Tray Icon Only Mode**: Up to 8 independent fixed-`GUID` system tray icons (released immediately via `NIM_DELETE + DestroyIcon` on unplug/hide), multi-device top accent strip (`<24px`) or crisp 2-char uppercase tag (`≥24px`), pixel-aligned `100` spacing with strict premultiplied BGRA alpha (zero white halo).
  - **0ms Instant Dual-View Fluent Flyout**: Clicking any widget slot or tray icon opens the Devices view in **0ms** with that mouse focused at the **top**, while a one-shot background probe checks all receivers for newly awakened mice and seamlessly upgrades their cards & taskbar capsules in place (truly sleeping mice are never woken). Clicking the footer **`⚙`** gear button (or right-click **`Preferences`**) switches smoothly in place to the built-in **Settings view**, where every pill applies & saves immediately with live preview; closing on blur or `Esc` immediately destroys the window and reclaims all GDI resources.
- **Real-Time Bilingual UI (ZH / EN)**: Built-in zero-allocation Chinese/English dictionary that auto-detects your Windows UI language on first launch (Chinese locales default to Simplified Chinese; all other locales default to English), with synchronized instant switching via the flyout footer **`English` / `简体中文`** button or the built-in Settings view **`Language`** pills, persisted in `settings.txt` (`language=zh|en`).

---

## Built-in Supported Devices

Uses a compile-time static whitelist with zero heap residency, works out of the box, and automatically ignores standard wired keyboards and mice:

| Brand / Series | Representative Models | VID / Protocol | Notes |
| :--- | :--- | :--- | :--- |
| **Pulsar** | TenZ 2.0, TenZ, X2H CrazyLight, X2 / Xlite / X3 / X2N, etc. | `3710` (`compx17`) | Shared 8K / LINK 2 dongles & wired mode; exact CID/MID model lookup, full 7-param quick editing (native `1 DPI` on 3955 / `10 DPI` on XS-1 low band), official Bibimbap voltage curve with anti-spike smoothing |
| **Scyrox** | V8s, V6s, V12M (plus earlier V8 / V6) | `395A` (`scyrox64`) / `3554` (`compx17`) | S-Center 2.0 64B & earlier CompX revisions; full 7-param quick editing (native `1 DPI` on both `395A` & `3554` 3955, synchronized `0x23` split X/Y, live `0x3C` ripple probe guard) |
| **ATK** | F1 V2 series, F1 Ultimate / Extreme / Ultra Max, A9 Ultimate, Zero, F1 V3 | `373B` (`compx17` / `nordic54`) | Covers both CompX 17B and Nordic nRF54L15 BITMOUSE 64B (`0x72`); full parameter read & verified write (`1 DPI` on PAW3955Master, `10 DPI` segmented steps on Ultra / BITMOUSE with stage RGB preservation; unverified sub-models stay safely read-only) |
| **WLmouse** | Beast X 8K / Mini / Pro / Max / Mini Pro / V2, Beast G, Miao, Sword X, Strider, Ying, Huan / Huan M, 1K Receiver, Beast X 4K | `36A7` (`wlmouse` / `wlmouse4k`) | Mainstream CompX Feature 0 (`FFFF` + `64/65B`, strictly isolating 512B LCD channel): live `0x8C GetDPIMax` detection (30K vs 50K for Huan / Huan M), full 7-param quick editing (native `1 DPI` + 11-stop `LODMulti` on Beast X V2 / Huan M), split X/Y preservation, `0x97` temp-DPI read-only guard; Gen.1 Beast X 4K (`A887/A888`) is strictly read-only |

---

## Usage

### 1. Desktop Resident Mode (Recommended)

Simply double-click the standalone `dist/battery_hub.exe` (Release builds use the Windows GUI subsystem with no console window flash):

- **Taskbar Widget (Default)**: Automatically docks to the left of the Windows 11 system tray using the unified dual-row capsule style for both 1 and 2+ mice (short model name + percentage + independent rounded status bar: red when ≤ 20%, green while charging, muted gray while sleeping), with `Compact` / `Standard` / `Large` size tiers and per-slot hover tooltips. Automatically falls back to numeric system tray icons if taskbar docking is unavailable.
- **Left-Click Widget / Tray Icon**: Opens the Windows 11 Fluent details flyout in **0ms** from cached state (focusing the clicked mouse at the **top**, with smooth `WM_MOUSEWHEEL` vertical scrolling when cards exceed screen height) while running a one-shot off-thread wake check across all receivers so any just-awakened mouse immediately refreshes its driver parameters in place without ever waking truly sleeping mice. Click any editable parameter cell to expand a borderless Fluent inline drawer:
  - **Precision DPI Editor**: One-click stage switching, direct numeric input, and symmetric hardware-resolution steppers—**`[-10]` `[-1]` `[Input]` `[+1]` `[+10]` `[✓]`** for native 1-DPI sensors or `±10` / `±50` for 10/50-step registers. **Holding any step button repeats smoothly (`350ms` initial delay / `75ms` repeat) and coalesces into a single flash-safe HID write `250ms` after release**; clicking `[✓]` or pressing `Enter` commits immediately and auto-collapses the editor.
  - **Other High-Frequency Settings**: Polling rate, LOD (compact 2-row 11-stop grid), auto-sleep, debounce, and sensor toggles execute on a one-shot background thread with live hardware readback and instant `Applying…` / `Saved` footer feedback. Sleeping mice are never woken up and cleanly display their last cached percentage.
  - The footer also includes a 4x supersampled `Segoe Fluent Icons` **`⚙`** gear button (switches in place to the built-in Preferences view), plus live **`English` / `简体中文`** and **`Refresh`** buttons; left-click again, click outside, or press `Esc` to destroy the card.
- **Built-in Flyout Preferences View** (opened via the footer **`⚙`** button or right-click **`Preferences`**, eliminating nested edge-clipping submenus):
  - Features a single top-left **`← Back`** control next to a refined `Preferences` title and a compact hint-only footer; every option **applies and saves instantly without closing the Flyout** (retaining focus across live display-mode switches):
    - **Display Mode**: `Taskbar Widget` / `Tray Icon Only` (independent per-mouse tray icons).
    - **Widget Size** (stays in place softly disabled in `Tray Icon Only` mode so card height never jumps): `Compact` (46px), `Standard` (64px, default), `Large` (76px).
    - **Polling Interval**: `5 min`, `10 min` (default), `15 min`.
    - **Language**: `简体中文` / `English`.
    - **Native Win11 Toggle Switches**: `Show Sleeping Devices` (unselect to keep only awake mice on the taskbar widget & multi-tray icons while sleeping mice remain visible in the Flyout) and `Launch at Startup` (adds/removes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\BatteryHub`), rendered with 4x supersampled anti-aliased capsule switches.
- **Right-Click Widget / Tray Icon** (clean flat 3-item menu, zero cascading submenus):
  - **Refresh Now**: Manually triggers a full device battery poll and reloads `custom_devices.txt` from the executable directory.
  - **Preferences**: Opens the Flyout directly in the built-in Preferences view.
  - **Exit**: Cleanly releases all windows and resources and exits.

### 2. Command-Line Mode (CLI)

Debugging, one-shot inspection, and write-verification subcommands can be invoked directly from PowerShell or a terminal:

```powershell
# Scan custom UsagePage (0xFF00~0xFFFF) and target vendor HID interfaces (add --all to list everything)
.\battery_hub.exe --probe

# Perform a single read of all whitelisted & custom mice with driver parameters (add --raw for raw hex & byte-by-byte decoding)
.\battery_hub.exe --once
.\battery_hub.exe --once --raw

# Dry-run write verification: print exact planned hex frames & checksums without sending
# Supports --sensor 3955|x2h|scyrox3955|scyrox64|atk|nordic54|wlmouse|wlmouse_v2|wlmouse_26k|wlmouse_1k|wlmouse4k
.\battery_hub.exe --set-dry-run --sensor scyrox64 dpi=783 polling=4000 lod=1.2
.\battery_hub.exe --set-dry-run --sensor wlmouse_v2 dpi=783 polling=8000 lod=1.2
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
   By default, the app stores minimal plain-text files `settings.txt` (persisting `display_mode`, `widget_size=compact|standard|large`, `poll_interval_mins`, `language=zh|en`, and `show_sleeping_in_taskbar=1|0`) and `battery_cache.txt` (unified wired/wireless battery smoothing cache tracking level, timestamps, and charging state) next to the executable, automatically falling back to `%LOCALAPPDATA%\battery_hub\` if the directory is not writable.

---

## Adding Support for More Mice

### Option 1: Zero-Compile External Extension (`custom_devices.txt`)

If a new mouse or receiver revision reuses one of the supported protocols (`compx17`, `scyrox64`, `nordic54`, `wlmouse`, `wlmouse4k`), or if you want to customize a built-in device's display name or multi-device taskbar short name, **no recompilation is required**:

1. Plug in the mouse or dongle and run `.\battery_hub.exe --probe` to inspect its `VID`, `PID`, and vendor HID channel signature:
   - `FF02:0002` with `In=17 Out=17` → `compx17`
   - `FF00:0002` with `In=64 Out=64` → `scyrox64`
   - `FF05:0001` with `In=64 Out=64` → `nordic54`
   - `FFFF:0000` with `Feat=64` or `65` → `wlmouse` (mainstream WLmouse; 512B LCD channel strictly excluded)
   - `FF00:0001` with `In=65 Out=65` → `wlmouse4k` (Gen.1 Beast X 4K read-only)
2. Create a UTF-8 plain-text file named `custom_devices.txt` in the same directory as `battery_hub.exe`, with one entry per line:

```text
# Format: VID,PID,protocol_id,display_name[,wired|wireless[,taskbar_short_name]]
# - VID / PID in hexadecimal (with or without 0x prefix)
# - protocol_id: compx17 | scyrox64 | nordic54 | wlmouse | wlmouse4k
# - 5th column (connection mode) is optional and defaults to wireless
# - 6th column (taskbar micro-capsule short name, <= 5 chars) is optional; auto-derived when omitted

0x3710,0x5599,compx17,Pulsar New Gen Wireless
395A,0099,scyrox64,Scyrox Future Wired,wired,V8s
373B,1999,nordic54,ATK Future nRF54,wireless,F1V3
36A7,A899,wlmouse,WLmouse Future 8K,wireless,Beast

# You can also override the display name and taskbar short name of a built-in device:
3710,5504,compx17,Pulsar TenZ 2.0 Mini,wireless,TenZ2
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
# Format check, lint, and full unit test suite (62 tests covering 4-protocol + WLmouse 4K codecs, LCD channel isolation, exact hid_path multi-device write routing, scrolled multi-card hit-testing, 4x supersampled gear/toggle switches, and 96/144 DPI Fluent layout)
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# Build size-optimized Release executable (opt-level = "z" + LTO + strip, ~583 KB single binary)
cargo build --release --locked
```

---

## Acknowledgements & References

This project referenced the following open-source projects and community documentation for HID protocol parsing and device catalog verification:

- [Wireless-Device-Battery-Monitor (BatteryHub)](https://github.com/ferloom/Wireless-Device-Battery-Monitor) (GPL-3.0) — Lightweight Windows wireless device battery monitoring design and CompX / ATK / WLmouse protocol reference
- [Fan4Metal/mouse_tray](https://github.com/Fan4Metal/mouse_tray) (GPL-3.0) — Nordic nRF54L15 (`0x72`) battery query protocol reference
- [zzy6-a/ScyroxTray](https://github.com/zzy6-a/ScyroxTray) — Scyrox S-Center 2.0 64-byte HID protocol reference
- [djnawara/mouse-gauge](https://github.com/djnawara/mouse-gauge) — WLmouse Feature 0 battery status code reference
- [OpenMouse Project](https://github.com/OpenMouse-Project) — Pulsar / ATK / Scyrox / WLmouse device catalog and CompX / BITMOUSE / Feature 0 / Beast X 4K protocol reference

---

## License

This project is open-sourced under the [GNU General Public License v3.0 (GPL-3.0)](LICENSE).
