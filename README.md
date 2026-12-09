<p align="center">
  <img src="assets/tinyflow-icon.svg" alt="TinyFlow Logo" width="108" height="108"/>
</p>

<h1 align="center">TinyFlow</h1>

> 面向 **Windows 11** 的极致省电、零外部依赖视频动态壁纸引擎（纯 Rust + Win32 / Media Foundation / DirectComposition，核心引擎不到 **1 MB**，内置开箱即播的 **2K 60fps 首尾无缝循环风景默认壁纸**，完整支持 **中文 / 日本語 / English / Español / Français** 五国语言）。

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

## 二、核心特性（v1.0.0）

### 开箱即播、丝滑原画播放与统一 Fluent 视觉
- **内置 2K 60fps 首尾无缝循环默认壁纸**：内置 `2560×1440 @ 60fps` 无音轨 H.264 日落海浪无缝循环动态壁纸，首次启动自动释放并播放（实测 MPO 硬解活跃内存 < 200 MB，休眠常驻 ~15 MB）。
- **4K/5K 原画零卡顿前瞻播放管线**：采用 **预解码前瞻（Decode → Wait → Present）** + **真实 PTS 节拍** + **DWM VBlank 柔和锁相环（PLL）**，将高码率解码与循环寻址耗时藏进帧间隔等待窗口，消除 30/60fps 在 60/120Hz 屏上的 3:1 相位抽动；活跃播放线程自动免除 EcoQoS 降频，后台与休眠态仍维持 0% CPU。
- **全链路统一毛玻璃主题 UI**：支持 **默认 / 暖色调 / 冷色调** 与浅深色自适应、**卡片 / 列表** 双布局实时热切、合并式顶部控制与视频组面板、**主题化 Direct2D 托盘右键悬浮菜单**（含内联展开最近壁纸）以及卡片右键压缩/移入回收站菜单；仅在检测到多屏时展示分屏切换控件，单屏界面更纯净。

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
- **首帧同步静态壁纸 + 原壁纸备份还原 + 独立分屏同步**：切换视频或填充模式时异步提取首帧同步至 `IDesktopWallpaper`（独立分屏模式按显示器分别同步），首次覆盖前自动备份用户原有 Windows 静态壁纸，关闭同步或卸载时完整还原不留痕迹。
- **合盖睡眠恢复 & 显卡驱动重启自愈**：监听 `PBT_APMSUSPEND` / `PBT_APMRESUMEAUTOMATIC` 与 `DXGI_ERROR_DEVICE_REMOVED / DEVICE_RESET`，睡眠前主动释放显存、唤醒/驱动更新后自动重建 D3D11 + DirectComposition + 桌面挂载层。
- **完整色域与 10-bit HDR10 (`P010`) 映射**：自动识别片源 BT.601 / BT.709 / BT.2020 与 Studio / Full Range，调用 `IDXGISwapChain3::SetColorSpace1` 与 `ID3D11VideoContext1` 防止画面发灰或过曝。
- **免改 `config.ini` 的图形化应用黑白名单**：在 **「播放与节能」** 页直接通过 **当前运行窗口一键捕获标签** 或 **原生 `.exe` 选择器** 增删强制释放显存黑名单与忽略遮挡白名单；同时自动检测失效视频卡片并支持一键清理。

### 日常体验与零依赖省电转码
- **零着色器护眼调暗（0%–60%）**：使用 `2×2` 预乘黑色 `IDCompositionSurface`（仅占 16 字节显存，零 Pixel Shader）提升桌面图标文字可读性。
- **播放倍速调节（0.5x / 0.75x / 1.0x / 1.25x）**：0.75x 舒缓慢放同时进一步降低解码功耗。
- **多显示器双模式**：支持 **同步全屏 (`Clone`)** 与 **独立分屏 (`Independent`)**，每块屏幕独立适配各自物理分辨率与缩放比例。
- **跟随 Win11 浅色 / 深色主题日夜切换 + 定时轮播**：可为当前视频一键设为浅色/深色壁纸，或按 15/30/60 分钟 / 每次开机自动轮播壁纸库。
- **快捷操作全覆盖**：托盘右键展开最近 6 条壁纸快速切换、**鼠标中键点击托盘一键暂停/恢复**；全局热键 `Ctrl+Alt+Shift+P` 暂停/恢复、`Ctrl+Alt+Shift+N` 下一张；设置窗支持 `Esc` 关闭、`Ctrl+1/2/3` 切标签页。
- **内置零依赖「省电转码」（无需 FFmpeg）**：基于 Windows 原生 Media Foundation `IMFSinkWriter` 离线硬件编码，一键剥离音轨并生成 ≤1080p / ≤30fps 的低功耗 H.264 副本（支持设置页一键点击或命令行 `--optimize`）。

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

- **三层递进硬件呈现管线**（复刻 Chromium `SwapChainPresenter` 思路）：
  1. `IDXGIDecodeSwapChain`（DPB 纹理数组零拷贝 MPO）
  2. `IDXGIFactoryMedia::CreateSwapChainForCompositionSurfaceHandle`（原生 `NV12` / `P010` + `CopySubresourceRegion` + `DirectComposition` 硬件缩放 **MPO**，零 YUV→RGB 转换与 3D 着色器）
  3. `ID3D11VideoProcessorBlt` + Flip Composition SwapChain（带显式色域转换的固定管线兜底）
- **物理禁用音频管线**：`IMFSourceReader` 只勾选首条视频流，永不初始化音频解码器与 WASAPI 会话。
- **深度笔记本与游戏零影响**：
  - `DXGI_GPU_PREFERENCE_MINIMUM_POWER` 优先锁定核显，避免唤醒独显（保持 D3cold）。
  - Win11 **EcoQoS** 锁定 E-Core 小核调度，绝不调用 `timeBeginPeriod(1)` 破坏系统 15.6ms 时钟合并。
  - `SetWinEventHook` + `DWMWA_CLOAKED` + `HRGN` 单屏精确遮挡（连多窗口拼贴也能精准识别），全屏游戏、黑名单应用与长时遮挡自动销毁解码器并调用 `IDXGIDevice3::Trim()` + 工作集裁剪，休眠态常驻内存约 **5 MB**、显存归零。
- **原生适配 Windows 11 24H2 / 25H2**：运行时自动探测 `RaisedDesktop` 与传统 `WorkerW` 双拓扑，支持 `explorer.exe` 重启自愈与多屏热插拔。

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
