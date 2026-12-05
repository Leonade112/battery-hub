# BatteryHub

这是作者自用的一款插件，目前只支持自用的一些鼠标(Pulsar Tenz 2.0, X2H Crazylight, Scyrox V8s, V6s, ATK F1V2)
极轻量的 Windows 无线鼠标电量与驱动参数监控工具，采用 **纯 Rust + 原生 Win32 API（仅依赖 `windows` crate）** 编写，零 WebView / Electron / Qt / JSON 序列化依赖。

- **极致轻巧**：单文件绿色可执行程序 `dist/battery_hub.exe` 仅 **~323 KB**，桌面常驻内存实测约 **1.1~1.5 MB**。
- **绝不额外耗电**：后台默认每 10 分钟静默轮询一次；当系统空闲 ≥ 3 分钟（`GetLastInputInfo`）时自动跳过 HID 通信，绝不唤醒休眠鼠标；后台仅发送最小电量查询包。
- **零驱动冲突**：每次读取采用短生命周期 HID 句柄，读完立即关闭，与官方网页驱动（`bbb.pulsar.gg`、S-Center、ATK Hub）完全兼容不抢占通道。
- **Win11 原生体验**：任务栏右下角透明 Fluent 挂件 `[🖱️ 86%]`（4× 超采样渲染、自适应深浅任务栏与多屏 DPI）+ 经典单格托盘数字图标双模式自由切换；左键懒加载详情卡片，失焦或按 `Esc` 立即销毁并回收全部 GDI 资源。

---

## 内置支持设备

内置静态白名单零堆内存驻留，开箱即用，且自动忽略普通有线键鼠：

| 品牌 / 系列 | 代表型号 | VID / 通道协议 | 说明 |
| :--- | :--- | :--- | :--- |
| **Pulsar** | TenZ 2.0、TenZ、X2H CrazyLight、X2 / Xlite / X3 / X2N 等 | `3710` (`compx17`) | 支持共享 8K / LINK 2 接收器与有线充电模式；通过 CID/MID 精确定位型号，采用官方 Bibimbap 同款电压曲线与防虚高限速平滑 |
| **Scyrox** | V8s、V6s、V12M（及旧款 V8 / V6） | `395A` (`scyrox64`) / `3554` (`compx17`) | 兼容 S-Center 2.0 64 字节协议与早期 CompX 版本，自动识别接收器配对型号 |
| **ATK** | F1 V2 系列、F1 Ultimate / Extreme / Ultra Max、A9 Ultimate、Zero、F1 V3 | `373B` (`compx17` / `nordic54`) | 覆盖 CompX 17 字节与 Nordic nRF54L15 64 字节（`0x72`）双平台 |

---

## 使用方式

### 1. 桌面常驻模式（推荐）

直接双击运行独立的 `dist/battery_hub.exe`（Release 已启用纯 GUI 子系统，无黑框闪烁）：

- **任务栏挂件（默认）**：自动挂载到 Windows 11 任务栏系统托盘区左侧，显示精致鼠标图标、百分比与底部微进度条（低电 ≤ 20% 红色、充电中绿色、休眠中柔和灰色）。若当前系统任务栏不支持挂载，将自动回退为系统托盘数字图标。
- **左键单击挂件 / 托盘图标**：懒加载弹出 Win11 Fluent 详情卡片，按需即时拉取在线鼠标的驱动参数（当前 DPI 与全部档位、回报率、LOD、自动休眠、去抖、Motion Sync、直线修正、波纹控制及鼠标/接收器固件版本）。休眠鼠标不会被唤醒，友好展示上次缓存电量。再次左键、点击空白处或按 `Esc` 立即销毁卡片。
- **右键单击挂件 / 托盘图标**：
  - `立即刷新`：手动触发一次全设备电量采集，并重新加载同目录 `custom_devices.txt`。
  - `显示模式`：在 `任务栏挂件 [🖱️ 86%]` 与 `仅系统托盘数字图标` 之间即时切换。
  - `轮询间隔`：支持 `5 分钟` / `10 分钟`（默认）/ `15 分钟`。
  - `开机自启`：在当前用户注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 中写入或移除 `BatteryHub`。
  - `退出`：彻底释放所有窗口与资源并退出。

### 2. 命令行模式（CLI）

在 PowerShell 或终端中可直接调用调试与采集子命令：

```powershell
# 扫描本机自定义 UsagePage (0xFF00~0xFFFF) 与目标厂商 HID 通道（加 --all 查看全部）
.\battery_hub.exe --probe

# 单次采集所有白名单与自定义鼠标电量及驱动参数（加 --raw 打印原始 Hex 与逐字节解析）
.\battery_hub.exe --once
.\battery_hub.exe --once --raw

# 托盘与挂件自检诊断模式
.\battery_hub.exe --tray-diag

# 查看命令行帮助
.\battery_hub.exe --help
```

---

## 重要使用提示

1. **务必在普通桌面权限下运行 GUI（切勿使用管理员权限启动）**
   请直接双击运行或在普通权限终端中启动，**不要**从“以管理员身份运行”的 PowerShell 中启动桌面挂件。受 Windows UIPI（用户界面特权隔离）机制限制，高权限进程无法正常与普通权限的 `explorer.exe` 任务栏和鼠标交互协同。
2. **开启「开机自启」前，请先将可执行文件放到固定目录**
   `dist/battery_hub.exe` 是完全独立的绿色单文件程序，开启 `开机自启` 时会记录当前 `.exe` 的绝对路径。建议先将其复制到长期固定的文件夹（例如 `C:\Tools\BatteryHub\battery_hub.exe`），再右键开启 `开机自启`，避免后续移动或删除下载目录导致自启失效。
   程序默认在同目录生成极简纯文本文件 `settings.txt`（配置）与 `battery_cache.txt`（电量平滑缓存）；若目录无写权限，会自动回退至 `%LOCALAPPDATA%\battery_hub\`。

---

## 扩展支持更多鼠标

### 方式一：免编译外置扩展（`custom_devices.txt`）

只要新鼠标或新批次接收器复用已支持的协议（`compx17`、`scyrox64`、`nordic54`），或你想自定义已有设备的显示名称，**无需重新编译**：

1. 插上鼠标或接收器，运行 `.\battery_hub.exe --probe` 查看其 `VID`、`PID` 与控制通道特征：
   - `FF02:0002` 且 `In=17 Out=17` → `compx17`
   - `FF00:0002` 且 `In=64 Out=64` → `scyrox64`
   - `FF05:0001` 且 `In=64 Out=64` → `nordic54`
2. 在 `battery_hub.exe` 同目录新建纯文本文件 `custom_devices.txt`（UTF-8 编码），按以下格式逐行添加：

```text
# 格式: VID,PID,协议ID,显示名[,wired|wireless]
# - VID / PID 为 16 进制，带或不带 0x 前缀均可
# - 协议ID 可选: compx17 | scyrox64 | nordic54
# - 第 5 列连接方式可省略，默认为 wireless

0x3710,0x5599,compx17,Pulsar New Gen Wireless
395A,0099,scyrox64,Scyrox Future Wired,wired
373B,1999,nordic54,ATK Future nRF54,wireless

# 也可为内置白名单设备覆盖自定义显示名称：
3710,5504,compx17,Pulsar TenZ 2.0 Mini
```

3. 保存后右键点击挂件/托盘选择 **`立即刷新`** 即可生效（无需重启程序）。

### 方式二：源码级接入全新私有协议（`src/protocol/`）

如需支持全新的私有 HID 协议，只需 4 步即可接入，同时保持零 JSON 与极低内存开销：

1. **登记协议与设备字典（`src/registry.rs`）**：在 `ProtocolKind` 枚举新增协议变体，并在编译期静态表 `const KNOWN_DEVICES` 中追加 `(VID, PID)` 条目（如需支持 `custom_devices.txt`，同步在 `parse_protocol_id` 注册协议 ID）。
2. **新增协议实现（`src/protocol/<new_proto>.rs`）**：严格拆分为两个只读入口，每次调用内部打开 `HidHandle` 并在函数结束时自动 `Drop` 关闭：
   - `read_battery(coll, spec) -> Result<BatteryInfo, ProtocolError>`：仅发送最小电量/在线命令，供后台低功耗轮询使用。
   - `read_driver_info(coll, spec) -> Result<DriverInfo, ProtocolError>`：读取 DPI / 回报率 / LOD / 固件等详参，仅在左键打开 Flyout 或 `--once` 时按需调用。
3. **接入协议分发（`src/protocol/mod.rs`）**：在 `collection_matches` 中精确限定新协议的 `usage_page`、`usage` 与报告长度，并在 `read_battery` / `read_driver_info` 中完成 `match` 分发。
4. **验证与构建**：补充协议帧解析单元测试，运行 `cargo test` 与 `cargo build --release`。

---

## 从源码构建

环境要求：Windows 10/11、Rust 工具链（Edition 2024）、MSVC Build Tools 与 Windows 10/11 SDK（含 `rc.exe`，由 `build.rs` 自动定位并将 `assets/app.rc` 中的多尺寸 `.ico` 图标、PerMonitorV2 + Common-Controls v6 清单及版本信息编译嵌入 `.exe`，无需任何第三方构建依赖）。

```powershell
# 格式化、静态检查与全量单元测试
cargo fmt -- --check
cargo clippy --all-targets -- -D warnings
cargo test

# 编译极致瘦身 Release 版本（opt-level = "z" + LTO + strip）
cargo build --release
```

---

## 致谢与参考

本项目在 HID 协议解析与设备字典校验过程中参考了以下优秀的开源项目与社区文档，特此致谢：

- [Wireless-Device-Battery-Monitor (BatteryHub)](https://github.com/ferloom/Wireless-Device-Battery-Monitor)（GPL-3.0）— Windows 轻量无线设备电量监控思路及 CompX / ATK 协议参考
- [Fan4Metal/mouse_tray](https://github.com/Fan4Metal/mouse_tray)（GPL-3.0）— Nordic nRF54L15 (`0x72`) 电量查询协议参考
- [zzy6-a/ScyroxTray](https://github.com/zzy6-a/ScyroxTray) — Scyrox S-Center 2.0 64 字节 HID 协议参考
- [OpenMouse Project](https://github.com/OpenMouse-Project) — Pulsar / ATK 设备列表与 CompX 协议参数参考

---

## 开源协议

本项目基于 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 协议开源发布。
