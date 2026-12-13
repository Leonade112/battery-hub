<div align="center">

# BatteryHub

**用不到 1 MB 的纯 Rust 原生 Win32 挂件，替代几百 MB～GB 的臃肿官方鼠标驱动。**

<p>
  <a href="https://github.com/Leonade112/battery-hub/releases"><img src="https://img.shields.io/badge/Windows-10%20%2F%2011-0078D4?style=flat-square&logo=windows11&logoColor=white" alt="Windows 10/11"></a>
  <img src="https://img.shields.io/badge/Rust-Edition%202024-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust 2024">
  <img src="https://img.shields.io/badge/Binary-~698%20KB-2EA043?style=flat-square" alt="Binary Size ~698 KB">
  <img src="https://img.shields.io/badge/RAM-~1.5--2.3%20MB-0E8A16?style=flat-square" alt="RAM ~1.5-2.3 MB">
  <img src="https://img.shields.io/badge/UI-Pure%20Win32%20%C2%B7%20Zero%20WebView-5319E7?style=flat-square" alt="Pure Win32 Zero WebView">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-blue?style=flat-square" alt="License: MIT"></a>
</p>

<p>
  <strong>简体中文</strong> ·
  <a href="README_en.md">English</a> ·
  <a href="https://github.com/Leonade112/battery-hub/releases">下载 Releases</a> ·
  <a href="https://github.com/Leonade112/battery-hub/issues">提交 <code>--probe</code> 适配新设备</a>
</p>

<!-- 实拍截图展示区（放入 assets/screenshots/ 后取消注释即可展示）
<p>
  <img src="assets/screenshots/taskbar_widget.png" alt="Win11 任务栏多设备挂件" width="680">
  <br>
  <img src="assets/screenshots/flyout_devices.png" alt="Fluent 详情卡片与高频参数编辑" width="340">
  <img src="assets/screenshots/flyout_settings.png" alt="内置偏好设置视图" width="340">
</p>
-->

</div>

---

## 为什么选择 BatteryHub？

| 维度 | BatteryHub | 传统官方桌面驱动（Electron / WebView / 多服务套件） |
| :--- | :--- | :--- |
| **程序体积** | 单文件绿色便携 **~698 KB**（仅依赖 `windows` crate） | 安装包与运行库通常 **200 MB ~ 1.5 GB+** |
| **常驻内存** | 实测约 **1.5 ~ 2.3 MB**，Flyout 关闭即 `DestroyWindow` 全回收 | 常驻 **150 MB ~ 600 MB+** |
| **后台进程 / 线程** | 单进程、**零常驻后台线程**（按需短命线程读写） | 多守护服务 + 浏览器内核子进程常驻 |
| **休眠鼠标续航** | 空闲 ≥ 3 分钟自动跳过 HID；后台仅最小电量包，**绝不唤醒休眠鼠标** | 高频心跳/灯效同步易反复唤醒鼠标耗电 |
| **官网网页驱动兼容** | **短生命周期 HID 句柄**，即用即关，零通道抢占 | 常驻独占接口，导致网页驱动无法连接或互相冲突 |
| **跨品牌多鼠标体验** | 单一挂件同屏监控 **9 大品牌**多只无线鼠标，统一交互与缓存 | 每换一个品牌就得多装一套开机自启全家桶 |

---

## 核心特性

### 1. Windows 11 原生 Fluent 美学与极简交互
- **统一双行任务栏微胶囊挂件（默认）**：紧贴系统托盘左侧自动停靠，无论单设备还是多设备均统一呈现精炼微胶囊，支持实时预览三档尺寸——**`紧凑`（46px）** / **`标准`（64px，含 `Segoe Fluent Icons` 细线鼠标图标）** / **`大号`（76px，醒目比例 + 2px 内容对齐状态条）**；多设备按稳定标识固定左右顺序不随休眠跳动。
- **多槽位托盘图标模式**：支持最多 8 枚独立固定 `GUID` 托盘数字图标（拔出/隐藏立即 `NIM_DELETE + DestroyIcon` 零残留），多设备附带顶部区分色条或双字母标签，`100` 像素对齐且严格预乘 Alpha 零白边。
- **0ms 秒开 + 双视图 Fluent Flyout**：左键点击任意设备格即 **0ms 秒开**并将该鼠标**置顶聚焦**，同时后台一次性线程静默复检所有接收器是否已唤醒；内置**偏好设置视图**（点击底部 4× 超采样 **`⚙`** 或右键极简 3 项菜单中的 **`偏好设置`** 进入），所有设置即时生效且支持实时预览，失焦或按 `Esc` 立即销毁回收全部 GDI 资源。

### 2. 免装官驱的高频参数快捷调节
- **硬件级真分辨率 DPI 微调**：支持一键切档、直接输入整数，以及按底层寄存器真实能力开放 **`[-10]` `[-1]` `[输入]` `[+1]` `[+10]` `[✓]`**（1 DPI 传感器）或 `±10` / `±50` 对称步进；**长按连续步进（`350ms` 起步 / `75ms` 连发），松手停顿 `250ms` 合并写入一次保护鼠标 Flash**，点 `[✓]` 或按 `Enter` 立刻提交并收起。
- **高频驱动项与 20K Turbo 模式**：在已核实写协议的型号上支持回报率、LOD（含 11 档 `0.7–1.7 mm`）、自动休眠、按键去抖、Motion Sync / 直线修正 / 波纹控制与 `20K 模式`（20,000 FPS）快捷切换。
- **多重防误写护栏**：所有写入均在一次性短命后台线程执行，强制经过**写前在线预检 → 固件能力探测（不支持自动屏蔽）→ 保留未改档位 / 分轴 Y / 原 RGB 颜色 → 写后硬件回读校验**；对无驱硬件、板载锁定态与未验证子型号严格保持只读。

### 3. 防虚高平滑电量 & 零堆静态双语
- **跨有线/无线统一防虚高状态机**：结合官方电压曲线与统一设备缓存键（`addr_xxxxxx` / 品牌配对 PID / 罗技 `0x0003` UnitID），插上充电线瞬间不跳变至 99% 虚高电压而是以 `+1.68%/min` 平滑爬坡，拔线后防浮电“只跌不涨”，断连超 30 分钟自动校准基线。
- **零堆静态中英双语**：首次运行自动跟随 Windows 系统语言，支持卡片底部 **`English` / `简体中文`** 或内置设置页一键实时切换，持久化保存于 `settings.txt`。

---

## 支持设备与协议矩阵

内置编译期静态白名单（零堆内存驻留），自动忽略普通有线键鼠；**所有状态严格对应当前源码实现，绝不虚标**：

> 图例：`✅ 完整读写` 已核实写字节并支持回读校验 · `👁️ 只读电量监控` 仅安全读取电量/状态 · `🔒 板载受限只读` 板载模式下锁定只读不切 Host

| 品牌 / 系列 | 覆盖代表型号 | VID / 协议 ID | 当前支持状态与安全边界 |
| :--- | :--- | :--- | :--- |
| **Pulsar** | TenZ 2.0、TenZ、X2H CrazyLight、X2 / Xlite / X3 / X2N 等 | `3710` (`compx17`) | ✅ **完整读写**：8K / LINK 2 接收器与有线模式；CID/MID 精确识别、3955 原生 `1 DPI`、XS-1 低段 `10 DPI`、20K 模式、Bibimbap 电压曲线平滑 |
| **Scyrox** | V8s、V6s、V12M（及旧款 V8 / V6） | `395A` (`scyrox64`)<br>`3554` (`compx17`) | ✅ **完整读写**：兼容 S-Center 2.0 64B 与早期 CompX；`395A` 与 `3554` 3955 均支持原生 `1 DPI`、分轴 Y 同步 `0x23`、`0x3C` 波纹与 20K 活体探测 |
| **ATK** | F1 V2 系列、F1 Ultimate / Extreme / Ultra Max、A9 Ultimate、Zero、F1 V3 | `373B` (`compx17` / `nordic54`) | ✅ **已验证型号读写** / 👁️ **未知子型号只读**：覆盖 CompX 17B 与 nRF54L15 BITMOUSE 64B (`0x72`)；保留各档原 RGB，未验证型号自动只读兜底 |
| **WLmouse（万灵）** | Beast X 8K / Mini / Pro / Max / Mini Pro / V2、Beast G、Miao、Sword X、Strider、Ying、Huan / Huan M、1K 接收器、Beast X 4K | `36A7` (`wlmouse` / `wlmouse4k`) | ✅ **主流全系读写** / 👁️ **初代 Beast X 4K 只读**：`FFFF` + `64/65B` 严格隔离 512B 屏幕通道；`0x8C` 区分 30K/50K、V2/Huan M 原生 `1 DPI` + 11 档 `LODMulti` + 20K 联动、`0x97` 临时 DPI 只读锁 |
| **LAMZU（兰族）** | Atlantis / Maya / Thorn (`3554`)；Maya X、Inca 8K、Paro Aurora、Tachi、Aurora 1K/8K 接收器 (`373E` / `37B0`) | `3554` (`compx17`)<br>`373E`・`37B0` (`lamzu`) | ✅ **已验证款读写**（`3554` / Maya X / Inca 8K / 共享接收器）/ 👁️ **其余未验证 `37B0` 款只读**：`373E` 严格仅匹配兰族白名单 PID（绝不误认非兰族 OEM），排除 DFU 引导模式，1K 接收器封顶 1000 Hz |
| **BenQ ZOWIE（卓威）** | EC-CW (`8005`/`8006`)、U2 (`8008`)、DW 4K 接收器 (`800A`) | `04A5` (`zowie`) | 👁️ **只读电量监控（无驱硬件）**：DW/U2 双通道 (`0xFF03`/`0xFF04`) 与 EC-CW 毫伏电压读取，接入放电曲线与平滑缓存，Flyout 标注“无驱硬件” |
| **MCHOSE（迈从）** | L7 / M7 / A7 / K7 Ultra (`5253`/`3837`/`41E4`)；A5 Gen1 (`2023`)；A7/K7/L7/M7 V2/V3 (`3837` M HUB)；G3 V2 (`3837:4245`/`418C`) | `5253`・`3837`・`41E4`・`2023` (`mchose`) | ✅ **L7/M7/A7/K7 取反通道读写** / 👁️ **A5 Gen1・M HUB V3+・G3 V2 严格只读隔离**：强制拦截未充电 `0%` 离线假读数为休眠态；G3 V2 彻底隔离，绝不下发跨分支写包 |
| **Razer（雷蛇）** | Viper V2/V3 Pro、Viper V3 HyperSpeed、DeathAdder V3/V4 Pro、Basilisk V3 Pro、Naga V2 Pro、Orochi V2、Cobra Pro 等 | `1532` (`razer`) | ✅ **已验证款读写**（DPI / 休眠 / 仅限 `125/500/1000 Hz`）/ 👁️ **其余款与 HyperPolling 8K 只读**：91B Feature + 字节 88 XOR CRC，单接口防扇出（`MI_00` 优先、兼容新款 `MI_03` 如 DeathAdder V4 Pro），`0x01` 忙重试与 `0x04`/0% 休眠保护 |
| **Logitech（罗技）** | Lightspeed / Logi Bolt / Unifying 接收器（1..6 多槽位）及 G Pro X Superlight 1/2、G502 X 等直连 USB 模式 | `046D` (`logitech`) | 🔒 **板载受限只读** / ✅ **Host 会话可写**：自动配对 `0xFF00:1/2` (7B/20B) 与过滤键盘；优先 `0x0003` UnitID 生成跨有线/无线统一键并保活休眠槽位；电量 `0x1004 → 0x1001 → 0x1000` 回退；**检测到 `0x8100` 板载内存模式时绝不自动切 Host，锁定只读并提示** |

---

## 快速开始

1. 从 [Releases](https://github.com/Leonade112/battery-hub/releases) 下载单文件 `battery_hub.exe` 并放到长期固定目录（如 `C:\Tools\BatteryHub\battery_hub.exe`）。
2. **以普通桌面用户权限直接双击运行**（切勿用管理员权限运行，否则受 Windows UIPI 隔离机制限制无法与 `explorer.exe` 任务栏协同）。
3. **左键单击**任务栏微胶囊或托盘图标打开详情卡片，点击参数即可快捷调节；点击底部 **`⚙`** 或**右键 → `偏好设置`** 调整挂件尺寸、显示模式、语言与开机自启。

---

## 高级文档与工具链

<details>
<summary><strong>📌 免编译外置扩展新设备（<code>custom_devices.txt</code>）</strong></summary>

只要新鼠标或新批次接收器复用已支持协议（`compx17` | `scyrox64` | `nordic54` | `wlmouse` | `wlmouse4k` | `lamzu` | `zowie` | `mchose` | `razer` | `logitech`），或想自定义已有设备的名称与任务栏简称，**无需重新编译**：

1. 运行 `.\battery_hub.exe --probe` 查看设备的 `VID`、`PID` 与控制通道特征。
2. 在 `battery_hub.exe` 同目录新建 UTF-8 纯文本文件 `custom_devices.txt`：

```text
# 格式: VID,PID,协议ID,显示名[,wired|wireless[,任务栏简称]]
# - VID / PID 为 16 进制，带或不带 0x 前缀均可
# - 第 5 列可省略，默认 wireless；第 6 列任务栏简称（<= 5 字符）可省略

0x3710,0x5599,compx17,Pulsar New Gen Wireless
395A,0099,scyrox64,Scyrox Future Wired,wired,V8s
373B,1999,nordic54,ATK Future nRF54,wireless,F1V3
36A7,A899,wlmouse,WLmouse Future 8K,wireless,Beast
37B0,0099,lamzu,LAMZU Future 8K,wireless,Lamzu
04A5,8099,zowie,ZOWIE Future Wireless,wireless,Zowie
3837,4999,mchose,MCHOSE Future,wireless,MCH
1532,00F9,razer,Razer Future,wireless,Razer
046D,C599,logitech,Logitech Receiver,wireless,Logi

# 覆盖内置设备的显示名称与任务栏简称：
3710,5504,compx17,Pulsar TenZ 2.0 Mini,wireless,TenZ
```

3. 保存后右键挂件/托盘点击 **`立即刷新`** 即刻生效。配置与缓存文件（`settings.txt`、`battery_cache.txt`）默认保存在 `.exe` 同目录，若无写权限则自动回退至 `%LOCALAPPDATA%\battery_hub\`。

</details>

<details>
<summary><strong>🛠️ CLI 诊断、原帧抓包与写入演练命令</strong></summary>

```powershell
# 扫描本机自定义 UsagePage (0xFF00~0xFFFF) 与目标厂商 HID 通道（加 --all 查看全部）
.\battery_hub.exe --probe

# 单次采集所有白名单与自定义鼠标电量及驱动参数（加 --raw 打印完整 Hex 与逐字节解析）
.\battery_hub.exe --once
.\battery_hub.exe --once --raw

# 写入演练模式（不真发给鼠标，仅打印完整 TX 报文与校验和）
# 支持 --sensor 3955|x2h|scyrox3955|scyrox64|atk|nordic54|wlmouse|wlmouse_v2|lamzu|zowie|mchose|razer|logitech|logitech_onboard
.\battery_hub.exe --set-dry-run --sensor scyrox64 dpi=783 polling=4000 lod=1.2
.\battery_hub.exe --set-dry-run --sensor wlmouse_v2 dpi=783 polling=8000 turbo=on
.\battery_hub.exe --set-dry-run --sensor razer polling=500 sleep=300
.\battery_hub.exe --set-dry-run --sensor logitech dpi=1600 polling=500

# 真机写入诊断模式：执行单次写入并逐帧打印 TX/RX ACK 耗时与硬件回读确认
.\battery_hub.exe --verify-write stage=2

# 托盘与挂件自检诊断模式 / 帮助
.\battery_hub.exe --tray-diag
.\battery_hub.exe --help
```

</details>

<details>
<summary><strong>🧱 从源码构建与单元测试（Windows 10/11 + Rust Edition 2024）</strong></summary>

环境要求：Windows 10/11、Rust 稳定版（Edition 2024）、MSVC Build Tools 与 Windows 10/11 SDK（含 `rc.exe`，由 `build.rs` 自动编译嵌入 `assets/app.rc` 中的图标、PerMonitorV2 清单与版权信息）。

```powershell
# 格式化校验、零告警 Clippy 静态检查与全部 77 项单元测试
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# 编译极致瘦身 Release 版本（opt-level = "z" + LTO + strip，单文件产物约 698 KB）
cargo build --release --locked
```

</details>

---

## 致谢与参考

本项目在协议规范、HID 报告结构、电量曲线及设备 VID/PID 调研过程中参考了以下公开社区项目与文档（所有 Rust 代码均为独立 Clean-room 原生实现），特此致谢：

- [OpenMouse Project](https://github.com/OpenMouse-Project) — 多品牌鼠标 HID 协议规范、报文格式与设备 VID/PID 调研参考
- [ferloom/Wireless-Device-Battery-Monitor](https://github.com/ferloom/Wireless-Device-Battery-Monitor) — Windows 轻量无线外设电量监控及 ZOWIE / MCHOSE / Razer / Logitech 报文结构参考
- [Fan4Metal/mouse_tray](https://github.com/Fan4Metal/mouse_tray) — Nordic nRF54L15 (`0x72`) 电量查询协议调研参考
- [zzy6-a/ScyroxTray](https://github.com/zzy6-a/ScyroxTray) — Scyrox S-Center 2.0 64 字节 HID 报文格式调研参考
- [djnawara/mouse-gauge](https://github.com/djnawara/mouse-gauge) — WLmouse Feature 0 电量状态码参考
- [OpenRazer](https://github.com/openrazer/openrazer) — Razer 90 字节 HID Feature Report 规范与设备 ID 列表参考

---

## 开源协议

本项目基于 **[MIT License](LICENSE)** 开源发布。
