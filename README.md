# BatteryHub

**简体中文** | [English](README_en.md)

极轻量的 Windows 无线鼠标电量与驱动参数监控工具，采用 **纯 Rust + 原生 Win32 API（仅依赖 `windows` crate）** 编写，零 WebView / Electron / Qt / JSON 序列化依赖。

- **极致轻巧**：单文件绿色可执行程序 `battery_hub.exe` 仅 **~583 KB**，桌面常驻内存实测约 **1.5~2.3 MB**，零常驻后台线程。
- **高频参数快捷修改（四协议全解锁）**：现已完整支持 **`Compx17`、`Scyrox64`、`Nordic54` 与 `Wlmouse`** 四套主流协议（覆盖 Pulsar、Scyrox、ATK 及万灵 WLmouse 全系有线/无线批次，并对初代万灵 Beast X 4K 提供只读监测）的高频参数读取与安全写入——包括 **DPI 切档、按硬件真实寄存器分辨率开放的 `±1 / ±10 / ±50` 长按防抖步进与直接输入、回报率、LOD（含 0.7~1.7 mm 11 档 `LODMulti`）、自动休眠、按键去抖与传感器开关**（Motion Sync / 直线修正 / 波纹控制）。写入在一次性短命后台线程执行，零 UI 卡顿；具备写前无线在线预检、固件不支持项探测保护（如 Scyrox `0x3C` 波纹探测、万灵幻/幻 M `0x97` 临时特殊 DPI 只读锁、512B 屏幕通道严格隔离）、未改档位/分轴 Y/原 RGB 颜色保留及写后硬件回读校验，绝不干扰电量平滑缓存。
- **绝不额外耗电**：后台默认每 10 分钟静默轮询一次；当系统空闲 ≥ 3 分钟（`GetLastInputInfo`）时自动跳过 HID 通信，绝不唤醒休眠鼠标（含万灵 `0xA0` 休眠态零唤醒）；后台仅发送最小电量查询包。
- **防虚高平滑电量**：采用官方 Bibimbap 同款电压曲线与跨有线/无线统一平滑状态机——有线与 2.4G 模式自动对齐同一物理鼠标缓存键（`addr_xxxxxx` / 品牌配对 PID / 同品牌无线兄弟键），插上充电线瞬间（含系统空闲跳过轮询后）绝不跳变至 99% 虚高电压，而是锁定插线前电量按 `+1.68%/min` 平滑爬坡；拔线后防浮电“只跌不涨”。
- **零驱动冲突**：每次读写采用短生命周期 HID 句柄，操作完立即关闭，与官方网页驱动（`bbb.pulsar.gg`、S-Center、ATK Hub、`gm.wlmouse.gg`）完全兼容不抢占通道。
- **Win11 原生多设备体验**：
  - **任务栏挂件模式（默认）**：支持在偏好设置中实时预览并切换 **`挂件尺寸`** 三档——`紧凑`（46px 纯双行文字）/ `标准`（64px 默认，左细线鼠标图标 + 右双行 Fluent 微卡片）/ `大号`（76px 更大图标、加粗百分比与 2px 内容对齐进度条）；任务栏多设备按稳定标识固定左右顺序不随休眠跳动，支持逐槽悬停高亮、单设备 Tooltip 与 `显示休眠设备` 开关。
  - **仅托盘图标模式**：支持最多 8 枚独立固定 `GUID` 托盘数字图标（拔出或隐藏立即 `NIM_DELETE + DestroyIcon` 零残留），多设备自动附带顶部区分色条（`<24px`）或双字母紧凑标签（`≥24px`），`100` 采用像素对齐防粘连与严格预乘 Alpha 零白边渲染。
  - **0ms 秒开 + 双视图 Fluent Flyout**：点击任意挂件微胶囊或托盘图标均 **0ms 秒开**鼠标列表视图并将所点击鼠标**置顶聚焦**，同时在一次性短命后台线程自动对所有已插接收器做轻量在线复检（刚刚唤醒的鼠标会自动拉取驱动参数并原位刷新卡片与挂件，桌面上真正睡着的鼠标绝不唤醒）；点击底部 **`⚙`** 齿轮按钮（或右键菜单 **`偏好设置`**）可原地丝滑切换至**内置设置视图**，所有偏好胶囊点击即生效并支持实时预览挂件尺寸，失焦或按 `Esc` 立即销毁并回收全部 GDI 资源。
- **中英双语实时切换**：内置零堆内存静态双语词典，首次运行自动跟随系统界面语言（中文系统默认简体中文，非中文系统默认 English）；支持通过卡片底部 **`English` / `简体中文`** 按钮或内置设置视图中的 **`界面语言`** 胶囊实时联动切换，并持久化至 `settings.txt`（`language=zh|en`）。

---

## 内置支持设备

内置静态白名单零堆内存驻留，开箱即用，且自动忽略普通有线键鼠：

| 品牌 / 系列 | 代表型号 | VID / 通道协议 | 说明 |
| :--- | :--- | :--- | :--- |
| **Pulsar** | TenZ 2.0、TenZ、X2H CrazyLight、X2 / Xlite / X3 / X2N 等 | `3710` (`compx17`) | 共享 8K / LINK 2 接收器与有线模式；CID/MID 精确识别型号，支持全 7 项高频写入（3955 原生 `1 DPI` 步进 / XS-1 低段位 `10 DPI` 步进），官方 Bibimbap 电压曲线防虚高平滑 |
| **Scyrox** | V8s、V6s、V12M（及旧款 V8 / V6） | `395A` (`scyrox64`) / `3554` (`compx17`) | 兼容 S-Center 2.0 64B 与早期 CompX 版本；全 7 项高频写入（`395A` 与 `3554` 3955 均开放原生 `1 DPI` 步进、独立 X/Y 同步 `0x23`、`0x3C` 波纹先探测后开放） |
| **ATK** | F1 V2 系列、F1 Ultimate / Extreme / Ultra Max、A9 Ultimate、Zero、F1 V3 | `373B` (`compx17` / `nordic54`) | 覆盖 CompX 17B 与 Nordic nRF54L15 BITMOUSE 64B (`0x72`) 双平台；支持高频参数读取与已验证写入（PAW3955Master `1 DPI` / Ultra 与 BITMOUSE `10 DPI` 分段步进，保留各档原 RGB 颜色，未知子型号自动只读兜底） |
| **WLmouse（万灵）** | Beast X 8K / Mini / Pro / Max / Mini Pro / V2、Beast G、Miao、Sword X、Strider、Ying、Huan / Huan M、1K 接收器、Beast X 4K | `36A7` (`wlmouse` / `wlmouse4k`) | 主流 CompX Feature 0 通道（严格按 `FFFF` + `64/65B` 隔离 512B 屏幕通道）：自动探测 `0x8C GetDPIMax`（30K / 50K 区分 Huan 与 Huan M）、支持全 7 项高频写入（Beast X V2 / Huan M 原生 `1 DPI` + 11 档 `LODMulti`）、保留分轴 Y、`0x97` 临时 DPI 自动只读锁保护；初代 Beast X 4K (`A887/A888`) 为只读电量与参数监测 |

---

## 使用方式

### 1. 桌面常驻模式（推荐）

直接双击运行独立的 `dist/battery_hub.exe`（Release 已启用纯 GUI 子系统，无黑框闪烁）：

- **任务栏挂件（默认）**：自动挂载到 Windows 11 任务栏系统托盘区左侧。单设备与多设备统一采用双行微胶囊样式（上行型号简称、下行百分比与独立圆角状态条：低电 ≤ 20% 红色、充电中绿色、休眠中柔和灰色），支持 `紧凑` / `标准` / `大号` 三档尺寸与逐槽悬停 Tooltip。若当前系统任务栏不支持挂载，将自动回退为系统托盘数字图标。
- **左键单击挂件 / 托盘图标**：使用缓存 **0ms 秒开** Win11 Fluent 详情卡片（多设备下自动将所点击鼠标**置顶**，超出屏幕高度时支持鼠标滚轮垂直滚动），同时在后台短命线程自动复检所有接收器是否已唤醒，并按需拉取在线鼠标的驱动参数原位刷新卡片（真正休眠中的鼠标绝不会被唤醒）。点击任意支持修改的参数格即可原位展开无框 Fluent 抽屉快捷调节：
  - **DPI 精细微调**：支持一键切档、直接输入目标整数 DPI，以及按硬件寄存器真实分辨率动态呈现 **`[-10]` `[-1]` `[输入框]` `[+1]` `[+10]` `[✓]`**（1 DPI 传感器）或 `±10` / `±50` 对称步进条；**长按步进按钮可连续丝滑增减（`350ms` 起步 / `75ms` 连发），松手停顿 `250ms` 后才合并写入一次以保护鼠标 Flash**，点击 `[✓]` 或按 `Enter` 立即应用并自动收起编辑区。
  - **其余高频项**：回报率、LOD（支持 11 档两行紧凑展示）、自动休眠、去抖与传感器开关均在一次性短命后台线程完成写入并回读确认，底部即时显示 `应用中…` / `已保存` 状态反馈。休眠鼠标不会被唤醒，友好展示上次缓存电量。
  - 卡片底部提供 4× 超采样 `Segoe Fluent Icons` **`⚙`**（原位切换内置偏好设置视图）、**`English` / `简体中文`** 实时切换按钮与 **`刷新`** 按钮；再次左键、点击空白处或按 `Esc` 立即销毁卡片。
- **Flyout 内置偏好设置视图**（点击卡片底部 **`⚙`** 或右键 **`偏好设置`** 进入，无多级弹出菜单遮挡）：
  - 顶部左上角提供单一 **`← 返回`** 按钮与混排基线对齐的 `偏好设置` 标题，底部仅保留柔和的 `更改即时生效并自动保存` 提示；所有选项**点击即生效并自动保存且不关闭卡片**（切换显示模式时保持卡片稳固聚焦并实时预览）：
    - **显示模式**：`任务栏挂件` / `仅托盘图标`（多鼠标独立托盘图标）。
    - **挂件尺寸**（切至 `仅托盘图标` 时原地柔和灰态禁用，卡片高度恒定不跳动）：`紧凑`（46px）/ `标准`（64px，默认）/ `大号`（76px）。
    - **轮询间隔**：`5 分钟` / `10 分钟`（默认）/ `15 分钟`。
    - **界面语言**：`简体中文` / `English`。
    - **Win11 原生滑动开关**：`显示休眠设备`（取消后挂件与托盘仅保留在线鼠标，休眠鼠标仍可在详情卡片查看缓存）与 `开机自启`（写入/移除 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\BatteryHub`），采用 4× 超采样抗锯齿胶囊滑动开关渲染。
- **右键单击挂件 / 托盘图标**（极简单层 3 项，零级联子菜单）：
  - `立即刷新`：手动触发一次全设备电量采集，并重新加载同目录 `custom_devices.txt`。
  - `偏好设置`：直接打开 Flyout 并进入内置偏好设置视图。
  - `退出`：彻底释放所有窗口与资源并退出。

### 2. 命令行模式（CLI）

在 PowerShell 或终端中可直接调用调试、采集与写入校验子命令：

```powershell
# 扫描本机自定义 UsagePage (0xFF00~0xFFFF) 与目标厂商 HID 通道（加 --all 查看全部）
.\battery_hub.exe --probe

# 单次采集所有白名单与自定义鼠标电量及驱动参数（加 --raw 打印原始 Hex 与逐字节解析）
.\battery_hub.exe --once
.\battery_hub.exe --once --raw

# 写入演练模式：仅打印准备发送的完整 Hex 报文与校验和，不真发给鼠标
# 支持 --sensor 3955|x2h|scyrox3955|scyrox64|atk|nordic54|wlmouse|wlmouse_v2|wlmouse_26k|wlmouse_1k|wlmouse4k
.\battery_hub.exe --set-dry-run --sensor scyrox64 dpi=783 polling=4000 lod=1.2
.\battery_hub.exe --set-dry-run --sensor wlmouse_v2 dpi=783 polling=8000 lod=1.2
.\battery_hub.exe --set-dry-run --sensor nordic54 stage=3 dpi=810 sleep=300

# 真机写入诊断模式：执行单次写入并逐帧打印 TX/RX ACK 耗时与硬件回读确认
.\battery_hub.exe --verify-write stage=2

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
   程序默认在同目录生成极简纯文本文件 `settings.txt`（保存显示模式 `display_mode`、挂件尺寸 `widget_size=compact|standard|large`、轮询间隔 `poll_interval_mins`、界面语言 `language=zh|en` 及 `show_sleeping_in_taskbar=1|0`）与 `battery_cache.txt`（跨有线/无线统一平滑缓存，记录电量、状态时间戳与充电标志）；若目录无写权限，会自动回退至 `%LOCALAPPDATA%\battery_hub\`。

---

## 扩展支持更多鼠标

### 方式一：免编译外置扩展（`custom_devices.txt`）

只要新鼠标或新批次接收器复用已支持的协议（`compx17`、`scyrox64`、`nordic54`、`wlmouse`、`wlmouse4k`），或你想自定义已有设备的显示名称与多设备任务栏微胶囊简称，**无需重新编译**：

1. 插上鼠标或接收器，运行 `.\battery_hub.exe --probe` 查看其 `VID`、`PID` 与控制通道特征：
   - `FF02:0002` 且 `In=17 Out=17` → `compx17`
   - `FF00:0002` 且 `In=64 Out=64` → `scyrox64`
   - `FF05:0001` 且 `In=64 Out=64` → `nordic54`
   - `FFFF:0000` 且 `Feat=64` 或 `65` → `wlmouse`（主流万灵，自动隔离 512B 屏幕通道）
   - `FF00:0001` 且 `In=65 Out=65` → `wlmouse4k`（初代 Beast X 4K 只读）
2. 在 `battery_hub.exe` 同目录新建纯文本文件 `custom_devices.txt`（UTF-8 编码），按以下格式逐行添加：

```text
# 格式: VID,PID,协议ID,显示名[,wired|wireless[,任务栏简称]]
# - VID / PID 为 16 进制，带或不带 0x 前缀均可
# - 协议ID 可选: compx17 | scyrox64 | nordic54 | wlmouse | wlmouse4k
# - 第 5 列连接方式可省略，默认为 wireless
# - 第 6 列任务栏微胶囊简称（≤5 字符）可省略，未填时自动从型号提取（如 TenZ / V8s / Huan）

0x3710,0x5599,compx17,Pulsar New Gen Wireless
395A,0099,scyrox64,Scyrox Future Wired,wired,V8s
373B,1999,nordic54,ATK Future nRF54,wireless,F1V3
36A7,A899,wlmouse,WLmouse Future 8K,wireless,Beast

# 也可为内置白名单设备覆盖自定义显示名称与任务栏简称：
3710,5504,compx17,Pulsar TenZ 2.0 Mini,wireless,TenZ2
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
# 格式化、静态检查与全量单元测试（62 项单测：覆盖四协议+万灵4K编解码、屏幕通道隔离、跨设备与共享 PID 精确 hid_path 写路由、多卡滚动命中、4x 超采样齿轮/滑动开关与 96/144 DPI 排版校验）
cargo fmt -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked

# 编译极致瘦身 Release 版本（opt-level = "z" + LTO + strip，单文件产物约 583 KB）
cargo build --release --locked
```

---

## 致谢与参考

本项目在 HID 协议解析与设备字典校验过程中参考了以下优秀的开源项目与社区文档，特此致谢：

- [Wireless-Device-Battery-Monitor (BatteryHub)](https://github.com/ferloom/Wireless-Device-Battery-Monitor)（GPL-3.0）— Windows 轻量无线设备电量监控思路及 CompX / ATK / WLmouse 协议参考
- [Fan4Metal/mouse_tray](https://github.com/Fan4Metal/mouse_tray)（GPL-3.0）— Nordic nRF54L15 (`0x72`) 电量查询协议参考
- [zzy6-a/ScyroxTray](https://github.com/zzy6-a/ScyroxTray) — Scyrox S-Center 2.0 64 字节 HID 协议参考
- [djnawara/mouse-gauge](https://github.com/djnawara/mouse-gauge) — WLmouse Feature 0 电量状态码参考
- [OpenMouse Project](https://github.com/OpenMouse-Project) — Pulsar / ATK / Scyrox / WLmouse 设备列表及 CompX / BITMOUSE / Feature 0 / Beast X 4K 协议参考

---

## 开源协议

本项目基于 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 协议开源发布。
