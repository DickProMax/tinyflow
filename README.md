<p align="center">
  <img src="assets/tinyflow-icon.svg" alt="TinyFlow Logo" width="108" height="108"/>
</p>

<h1 align="center">TinyFlow</h1>

> 面向 **Windows 11** 的极致省电、零外部依赖单主屏视频动态壁纸引擎（纯 Rust + Win32 / Media Foundation / DirectComposition，`opt-level = 3` 常驻核心约 **1.1 MB**，内置 PE 尾部零内存映射自释放 **2K 60fps 首尾无缝循环风景默认壁纸**，深度休眠真 **0.0 MB 显存 / < 1 MB 内存**，完整支持 **中文 / 日本語 / English / Español / Français** 五国语言）。

[![Platform](https://img.shields.io/badge/Windows-11%2022H2--25H2-0078D4?logo=windows11)](https://github.com/DickProMax/tinyflow/releases)
[![Release](https://img.shields.io/github/v/release/DickProMax/tinyflow?label=Download)](https://github.com/DickProMax/tinyflow/releases/latest)
[![Languages](https://img.shields.io/badge/Languages-ZH%20%7C%20JA%20%7C%20EN%20%7C%20ES%20%7C%20FR-6366f1)](#五国语言支持)
[![Zero Dependencies](https://img.shields.io/badge/Dependencies-Zero%20DLLs-22c55e)](#为什么这么省电)
[![License](https://img.shields.io/badge/License-MIT-blue)](https://github.com/DickProMax/tinyflow)

---

## 一、下载与安装引导

TinyFlow 采用 **单文件自安装架构**（绿色免安装 + 内置规范安装与系统标准卸载），无需管理员权限，也无需安装 FFmpeg、mpv、WebView2、.NET 或 VC++ 运行时。

### 方式 1：直接下载单文件（最简单 · 推荐）

1. 前往 [**Releases 最新版本页**](https://github.com/DickProMax/tinyflow/releases/latest)，下载 **`tinyflow-x86_64-windows.exe`**（单文件自包含，已内嵌 2K 60fps 默认循环动态壁纸，无需额外下载素材）。
2. 直接双击运行：
   - **首次运行**会自动检测 Windows 系统显示语言（支持中/日/英/西/法）、自动释放并播放内置 **2K 60fps 日落海浪无缝循环壁纸**，同时弹出紧凑型 Win11 Mica 界面，**直接把本地 MP4 / MOV / MKV / WebM 视频拖进窗口**即可加入壁纸库并切换播放。
   - 若从「下载」文件夹运行，顶部会提示 **「一键安装」**，点击即可安装到 `%LOCALAPPDATA%\TinyFlow\tinyflow.exe`，同时自动创建 **开始菜单快捷方式** 与 **Windows「应用和功能」标准卸载项**。

### 方式 2：PowerShell 一行命令安装 / 升级

打开 Windows 终端（PowerShell，无需管理员权限），粘贴执行：

```powershell
irm https://raw.githubusercontent.com/DickProMax/tinyflow/main/install.ps1 | iex
```

脚本会自动从最新 GitHub Release 下载二进制、校验 `SHA256SUMS.txt`、平滑停止旧版进程、完成安装注册并自动启动。

### 方式 3：从源码构建

前置仅需 Rust MSVC 工具链与 Windows 11 SDK：

```powershell
git clone https://github.com/DickProMax/tinyflow.git
cd tinyflow
cargo test
cargo build --release
# 产物：target\x86_64-pc-windows-msvc\release\tinyflow.exe
```

---

## 二、核心特性（当前稳定版 `v1.0.0` · 测试版 `v1.1.0-beta.4`）

### 开箱即播、丝滑原画播放与统一 Fluent 视觉
- **内置 2K 60fps 首尾无缝循环默认壁纸（零内存驻留）**：采用 PE 尾部追加封装（Overlay Trailer）携带 `2560×1440 @ 60fps` 无音轨 H.264 默认壁纸，Windows PE 加载器永不将其映射进 RAM；安装时自动剥离并仅常驻 ~1.1 MB 精简引擎（实测 2K60 稳态活跃工作集约 **11–13 MB**，深度休眠 **0.2 MB 内存 + 0.0 MB 显存**）。
- **4K/5K 原画低显存零卡顿管线**：开启 `MF_LOW_LATENCY` 硬件解码 + `IDXGIDevice1::SetMaximumFrameLatency(1)` 极限单帧排队 + **预暂存即刻归还 DPB 纹理槽位（Decode → Stage & Drop Sample → Wait → 0.02ms Flip）** + **真实 PTS 节拍** + **DWM VBlank 柔和锁相环（PLL）**，配合守护进程 `MEMORY_PRIORITY_LOW` 低内存页驻留策略、**暂停 1.2s 帧冻结无损卸载解码器**与**全屏/休眠真零显存深度睡眠**，在不降 4K 分辨率与码率的前提下把运行时内存、显存和唤醒开销压到极限。
- **全链路统一毛玻璃主题 UI**：支持 **默认 / 暖色调 / 冷色调** 与浅深色自适应、**卡片 / 列表** 双布局实时热切、**壁纸页鼠标拖拽自由排位**、**运行时 AVX2 动态分发 SIMD 4K 缩略图降采样**、实时 **RAM + VRAM 双维遥测**、合并式顶部控制与视频组面板、**主题化 Direct2D 托盘右键悬浮菜单**以及卡片右键**「生成原画同码率 · 低显存加速副本」**/压缩/移入回收站菜单；专注极致单主屏渲染，消除副屏冗余窗口与交换链开销。

### 极端场景视觉稳定性（合盖/开盖、锁屏、现代待机与驱动重置）
- **零黑屏/绿屏原子首帧提交**：新建或重建硬件交换链时，先完成首帧解码拷贝与非阻塞 `Present(0)` 发布，再一次性原子挂接 DirectComposition 视觉树并启动 250ms 硬件淡入，彻底消除合盖唤醒、解锁或切换壁纸时的 1–2 帧黑屏/绿屏闪变；同时杜绝 `Present(1)` 在合盖或动态刷新率（DRR `60↔120Hz`）下的 VBlank 阻塞。
- **Win11 现代待机（S0ix）全事件自愈**：完整监听 `GUID_LIDSWITCH_STATE_CHANGE`（合盖/开盖，且兼容外接显示器合盖模式不误休眠）、`GUID_SESSION_DISPLAY_STATUS`（现代待机亮息屏）、`WTS_SESSION_UNLOCK`（Windows Hello 解锁）、`PBT_APMRESUMEAUTOMATIC` 与 `WM_DWMCOMPOSITIONCHANGED`。
- **静默 Z-Order 与拓扑防遮挡自愈**：唤醒/解锁/Explorer 重启后自动执行 350ms 快速检验 + 1500ms 稳态二次检验；若系统将 `WorkerW` 重插到壁纸之上或移动虚拟桌面原点，原地静默修正 Z-Order 与坐标（不重启解码器、0 闪烁）；搭配 `GetDeviceRemovedReason` 主动探活与连续 3 帧异常看门狗，驱动重置时防风暴冷却重建并自动重试。

### 全链路分辨率自动适应
- **零中断原地分辨率 / DPI / 旋转自适应**：监听 `WM_DISPLAYCHANGE`、`WM_DPICHANGED` 与 `WM_SETTINGCHANGE`（含任务栏工作区变化与缩放比例调整），采用 250ms 快速响应 + 850ms 拓扑稳定双阶段防抖；同屏分辨率切换时**原地调整宿主窗口与 GPU 交换链，不销毁解码器、不从头重启播放**；外接显示器热插拔自动重构拓扑。
- **精准比例与非方形像素（PAR）纠正**：读取视频 `MF_MT_PIXEL_ASPECT_RATIO` 与显示裁切偏移（`MF_MT_MINIMUM_DISPLAY_APERTURE`），按每块屏幕物理分辨率自动等比铺满/居中，边缘像素精确贴合无 1px 缝隙。
- **自适应屏幕分辨率的省电转码 & 设置窗**：内置 Media Foundation 省电转码自动探测主屏物理分辨率并区分横竖屏（竖屏视频不再被压扁，2K/3K 屏自动保留 2560px 清晰度）；设置窗在 `720p` 至 `4K @ 250% DPI` 下自动贴合工作区不越界，分辨率切换时即时居中重适配。

### 五国语言支持
- 内置 **中文 (`zh`)、日本語 (`ja`)、English (`en`)、Español (`es`)、Français (`fr`)** 完整界面、系统托盘菜单、托盘悬浮状态、文件选择器和卸载提示。
- **首次启动自动适配**：通过 `GetUserDefaultUILanguage()` 自动匹配系统语言，并自动选用对应语言的原生 DirectWrite 字体（`Microsoft YaHei UI` / `Yu Gothic UI` / `Segoe UI`）。
- **随时手动切换**：点击设置顶栏语言胶囊或进入 **「系统与诊断 → 界面语言」** 实时热切换（设置窗与后台托盘同步生效）。

### 稳定性、丝滑过渡与零配置规则
- **DWM 250ms 零着色器硬件淡入**：切换壁纸或从 `Hibernated` 唤醒时，通过 DirectComposition 原生 `IDCompositionEffectGroup` + 缓出曲线动画在 DWM 合成器内完成 250ms 硬件淡入（0% CPU），动画结束后自动卸载效果组恢复 100% 纯 MPO 直扫。
- **首帧同步静态壁纸 + 原壁纸备份还原**：切换视频或填充模式时异步提取首帧同步至 `IDesktopWallpaper`，首次覆盖前自动备份用户原有 Windows 静态壁纸，关闭同步或卸载时完整还原不留痕迹。
- **全显卡与全片源防弹级通用性**：内置**显示器亲和度智能选卡**（双显卡游戏本外接直连 4K 主屏自动命中所属显卡，杜绝跨 PCIe 拷贝与双份显存；笔记本内屏自动锁定核显保持独显 D3cold）、四级 D3D11 设备容错初始化、硬件→软件 MFT 无感回退，以及 **HDR10 在 SDR 显示器上的硬件自动色调映射**（彻底消除跨设备发灰/过曝）。
- **免改 `config.ini` 的图形化应用黑白名单**：在 **「播放与节能」** 页直接通过 **当前运行窗口一键捕获标签** 或 **原生 `.exe` 选择器** 增删强制释放显存黑名单与忽略遮挡白名单；同时自动检测失效视频卡片并支持一键清理。

### 日常体验与零依赖省电转码
- **零着色器护眼调暗（0%–60%）**：使用 `2×2` 预乘黑色 `IDCompositionSurface`（仅占 16 字节显存，零 Pixel Shader）提升桌面图标文字可读性。
- **播放倍速调节（0.5x / 0.75x / 1.0x / 1.25x）**：0.75x 舒缓慢放同时进一步降低解码功耗。
- **定时与播完自动轮播**：支持视频组按自定义勾选顺序或公平洗牌自动轮播（播完切换 / 15/30/60 分钟 / 每次开机）。
- **快捷操作全覆盖**：托盘右键展开最近 6 条壁纸快速切换、**鼠标中键点击托盘一键暂停/恢复**；全局热键 `Ctrl+Alt+Shift+P` 暂停/恢复、`Ctrl+Alt+Shift+N` 下一张；设置窗支持 `Esc` 关闭、`Ctrl+1/2/3` 切标签页。
- **内置零依赖「原画同码率·低显存重整」与省电转码（无需 FFmpeg）**：基于 Windows 原生 Media Foundation `IMFSinkWriter` + `ICodecAPI` Micro-DPB 编码（`0 B-Frames` + `MaxNumRefFrame=1`），可在保持 4K 原始分辨率与高码率画质不变的前提下将解码 DPB 显存砍掉 65%–75%，也可一键生成 2K / 1080p / 720p 低功耗副本。

---

## 三、命令行与维护指南

| 命令 | 说明 |
| :--- | :--- |
| `tinyflow.exe` | 一体化启动 TinyFlow（启动壁纸引擎并打开主界面；若已在运行则直接唤出主界面，关闭窗口后静默驻留托盘并释放 100% UI 内存） |
| `tinyflow.exe --silent` | 静默启动到系统托盘（开机自启自动使用此参数，不弹窗） |
| `tinyflow.exe --video "D:\a.mp4"` | 命令行切换壁纸（后台运行中实时热重载） |
| `tinyflow.exe --optimize "D:\4k.mp4"` | 使用系统原生 Media Foundation 生成无音轨、≤1080p/30fps 省电 H.264 副本 |
| `tinyflow.exe --install` | 免管理员安装至 `%LOCALAPPDATA%\TinyFlow`，创建开始菜单快捷方式与系统卸载项（可加 `--autostart`） |
| `tinyflow.exe --uninstall` | 完整卸载：优雅停止后台进程、清理开机自启、开始菜单快捷方式、卸载注册表与程序本体 |
| `tinyflow.exe --self-test "D:\a.mp4"` | 运行系统语言 / 硬件解码 / 色域 / MPO / 显存回收自检诊断 |

> **通过系统卸载**：规范安装后，可直接在 **Windows 设置 → 应用 → 安装的应用 → TinyFlow → 卸载**，或执行 `tinyflow.exe --uninstall` 一键彻底清理。

---

## 四、为什么这么省电？

- **四层递进全兼容硬件呈现管线**（复刻并扩展 Chromium `SwapChainPresenter`）：
  1. `IDXGIDecodeSwapChain`（SDR 8-bit DPB 纹理数组零拷贝 MPO）
  2. `IDXGIFactoryMedia::CreateSwapChainForCompositionSurfaceHandle`（原生 `NV12` / `P010` + `CopySubresourceRegion` + `DirectComposition` 硬件缩放 **MPO**，带严格色彩空间校验，零 YUV→RGB 转换与 3D 着色器）
  3. `ID3D11VideoProcessorBlt` + Flip Composition SwapChain（带输入/输出视图双缓存池与 HDR10→SDR 硬件色调映射）
  4. `D3D11 Universal HLSL Shader`（**编译期预编译原生 DXBC 字节码**，运行时零加载 `d3dcompiler_47.dll`，0 ms 启动，支持 5K/8K 超限分辨率及无 `VideoDevice` 精简驱动/WARP 环境的终极色彩与 ACES 色调映射兜底）
- **物理禁用音频管线**：`IMFSourceReader` 只勾选首条视频流，永不初始化音频解码器与 WASAPI 会话。
- **深度笔记本与游戏零影响**：
  - **显示器亲和度智能选卡**与 `IDXGIDevice1::SetMaximumFrameLatency(1)` 极限排队控制，单屏本锁定核显保持独显 D3cold，外接独显直连 4K 屏自动命中归属显卡杜绝跨 PCIe 复制。
  - Win11 **EcoQoS** 锁定 E-Core 小核调度，绝不调用 `timeBeginPeriod(1)` 破坏系统 15.6ms 时钟合并；剔除高噪声 `EVENT_OBJECT_LOCATIONCHANGE` 跨进程唤醒风暴，以低噪声 `SetWinEventHook` + 内核时钟合并 `SetCoalescableTimer` + 零堆分配栈上 `HRGN` 实现单主屏精确遮挡检测。
  - **真零显存深度休眠（0.0 MB VRAM）**：全屏游戏、黑名单应用、锁屏、息屏与长时遮挡自动彻底卸载 `MonitorPlayer` / `DirectComposition` / `ID3D11Device` 并执行 `MFShutdown()` + 工作集裁剪，连 D3D11 驱动上下文的 14–65 MB 显存底噪也全部归还给 3A 游戏与 AI 推理；返回桌面 ~50 ms 无感热唤醒并衔接 250ms 硬件淡入。
- **原生适配 Windows 11 24H2 / 25H2**：运行时自动探测 `RaisedDesktop` 与传统 `WorkerW` 双拓扑，支持 `explorer.exe` 重启自愈与主屏分辨率/DPI/外接切换自动适配。

---

## 五、常见问题（FAQ）

- **首次运行出现 Windows SmartScreen 提示怎么办？**
  开源个人构建未购买商业 EV 代码签名证书，首次运行点击「更多信息 → 仍要运行」即可；也可通过 `SHA256SUMS.txt` 校验或自行 `cargo build --release` 从源码编译。
- **如何确认当前真的走上了核显 + MPO 低功耗路径？**
  点击托盘打开设置 → 切到 **「系统与诊断」** 页，直接查看实时遥测卡片中的 **绑定显卡**、**桌面拓扑（`24H2+ Raised`）**、**呈现路径（`MPO Native NV12`）**、**D3D11VA 硬解** 与 **工作集内存**。
- **高码率 4K / 60fps 或软件解码视频耗电偏高怎么办？**
  在 **「壁纸」** 页**右键点击该视频卡片**，选择生成 `720p / 1080p / 2K` 压缩副本（或运行 `tinyflow.exe --optimize <视频路径>`），TinyFlow 会用 Windows 内置 Media Foundation 硬编生成无音轨低功耗 H.264 副本并加入壁纸库。

## 开发者

- **fUrUa**
- **搞哥毛哥首席大技霸**

## License

MIT
