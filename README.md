<p align="center">
  <img src="assets/tinyflow-icon.svg" alt="TinyFlow Logo" width="108" height="108"/>
</p>

<h1 align="center">TinyFlow</h1>

> 面向 **Windows 11** 的轻量级单主屏本地视频动态壁纸工具。基于 Rust 与系统原生 Win32 / Media Foundation / DirectComposition API 构建，无需外部解码器或运行库，提供简洁的图形设置界面与自动休眠策略，支持 **中文 / 日本語 / English / Español / Français** 五种界面语言。

[![Platform](https://img.shields.io/badge/Windows-11%2022H2--25H2-0078D4?logo=windows11)](https://github.com/DickProMax/tinyflow/releases)
[![Release](https://img.shields.io/github/v/release/DickProMax/tinyflow?label=Stable)](https://github.com/DickProMax/tinyflow/releases/latest)
[![Languages](https://img.shields.io/badge/Languages-ZH%20%7C%20JA%20%7C%20EN%20%7C%20ES%20%7C%20FR-6366f1)](#界面语言)
[![License](https://img.shields.io/badge/License-MIT-blue)](https://github.com/DickProMax/tinyflow)

---

## 一、版本说明与安装方式

TinyFlow 分为 **稳定版（`v1.0.0`）** 与 **测试版（`v1.2.0-beta.x`）** 两个发布通道：
- **稳定版**：标记为 GitHub `Latest`，适合日常稳定使用。
- **测试版**：在 Releases 页面标记为 `Pre-release`，包含近期新增功能与问题修复。

程序采用单文件绿色运行 + 内置用户级安装设计，无需管理员权限，也不依赖 FFmpeg、mpv、WebView2、.NET 或 VC++ 运行时。

### 方式 1：直接下载可执行文件（推荐）

1. 前往 [**Releases 页面**](https://github.com/DickProMax/tinyflow/releases) 下载 **`tinyflow-x86_64-windows.exe`**（安装包已附带一份 2K 60fps 默认循环壁纸素材）。
2. 双击运行：
   - 首次启动会自动匹配系统显示语言、释放并播放默认壁纸，同时打开主设置窗口。
   - 支持直接将本地 `MP4 / MOV / MKV / WebM` 等视频文件拖入窗口添加并播放。
   - 若从「下载」等临时目录运行，界面顶部会提供安装入口，可将程序安装到 `%LOCALAPPDATA%\TinyFlow\tinyflow.exe`，并写入开始菜单快捷方式与 Windows 标准卸载项。

### 方式 2：使用 PowerShell 脚本安装或升级（稳定版）

打开 Windows 终端（PowerShell，无需管理员权限），执行：

```powershell
irm https://raw.githubusercontent.com/DickProMax/tinyflow/main/install.ps1 | iex
```

脚本会自动从最新稳定版 Release 下载程序、校验 `SHA256SUMS.txt`、停止旧进程并完成安装与启动。

### 方式 3：从源码构建

构建环境需准备 Rust MSVC 工具链与 Windows 11 SDK：

```powershell
git clone https://github.com/DickProMax/tinyflow.git
cd tinyflow
cargo test --locked
cargo build --release --locked
# 构建产物：target\x86_64-pc-windows-msvc\release\tinyflow.exe
```

---

## 二、功能概览

### 播放与画面控制
- **单主屏本地视频播放**：专注于主显示器渲染，直接调用 Windows 原生 Media Foundation 解码并禁用音频流（不初始化音频解码器与 WASAPI 会话）。
- **画面填充与独立取景位置**：支持 **填满 / 适应 / 拉伸** 三种填充模式；在「填满」模式下，支持通过可视取景框拖拽或坐标输入（`X: 0%–100%`）自定义水平裁切位置，且每张壁纸独立保存取景位置。
- **播放参数调节**：支持帧率上限、播放倍速（`0.5x / 0.75x / 1.0x / 1.25x`）以及 `0%–60%` 画面调暗（通过 DirectComposition 叠加层实现，提高桌面图标文字可读性）。
- **macOS 风格同时间线动态屏保**：支持按空闲时长（`1m / 3m / 5m / 10m / 15m`）自动进入或一键预览全屏动态屏保；与桌面壁纸共享同一 DirectComposition 交换链与播放时间线，无黑屏跳转、零额外显存占用，任意键鼠操作后 320ms 平滑渐隐并即刻点击穿透回桌面。
- **静态壁纸同步与还原**：切换壁纸或填充设置时，自动按相同裁切比例提取首帧同步至 Windows 静态壁纸（`IDesktopWallpaper`），用于休眠与解锁过渡；首次同步前自动备份原桌面壁纸，关闭同步或卸载时恢复。

### 壁纸库与交互体验
- **原生 Win11 界面与主题**：基于 Direct2D / DirectWrite 绘制的 UI 2.0 左侧导航栏布局（壁纸 / 播放 / 节能 / 系统四页，窄屏自动折叠），支持浅色 / 深色与多套配色主题、网格 / 列表视图切换，以及鼠标拖拽调整壁纸排序。
- **派生性能副本折叠归组**：同源视频及其「原画低显存 / 2K / 1080p / 720p」派生副本自动合并为单张壁纸卡，在右键 / `⋯` 菜单中即可一键切换变体、生成缺失档位或批量清理派生副本（始终保护至少一份可播放文件存活）。
- **视频组与轮播**：支持自定义分组、按顺序或随机轮播（播完切换 / 定时切换 / 开机切换）。
- **本地格式优化与转码（免 FFmpeg）**：内置基于 Media Foundation `IMFSinkWriter` 的转码工具，支持生成「原画同码率 · 低显存优化副本」（无 B 帧、单参考帧以降低解码缓存占用），或按需转换为 `720p / 1080p / 2K` 较低功耗副本。
- **托盘与快捷键**：托盘右键支持快速切换最近壁纸、一键预览动态屏保、中键点击托盘图标可快速暂停/恢复；支持全局快捷键 `Ctrl+Alt+Shift+P`（暂停/恢复）与 `Ctrl+Alt+Shift+N`（下一张）。

### 资源占用与节能机制
- **策略 / 渲染进程解耦与 OS 级 0 MB 深度休眠**：
  - 常驻策略守护与按需拉起的 `--renderer` 渲染子进程分离（通过 Win32 Job Object 托管防孤儿进程），编码器/驱动异常时自动隔离恢复而不掉托盘。
  - 桌面窗口遮挡时自动暂停播放；持续暂停超过 1.2 秒后经由 VSync 帧对齐握手冻结画面并释放解码器与参考帧缓存，恢复时执行正向 PTS 预滚，消除倒退帧与 B 帧抽搐。
  - 检测到全屏应用、锁屏、息屏、远程桌面、黑名单程序或长时间遮挡时，进入深度休眠并优雅退出 `--renderer` 子进程，由操作系统彻底回收全部显存与驱动内存；返回桌面后按需无感拉起。
- **原子配置持久化与备份恢复**：`config.ini` 写入均执行 `sync_all()` + 重试型原子替换并维护 `config.ini.bak`，异常断电或主配置损坏时自动恢复。
- **图形化应用名单**：可在设置界面直接选择正在运行的窗口或 `.exe` 文件，配置「强制休眠名单」与「忽略遮挡名单」，无需手动编辑 `config.ini`。
- **系统状态适配**：监听显示器分辨率 / DPI / 缩放变更、现代待机（S0ix）亮息屏、笔记本合盖/开盖与 Explorer 重启事件，按需原地调整窗口尺寸或自动修复桌面层级。

### 界面语言
- 内置 **中文 (`zh`)、日本語 (`ja`)、English (`en`)、Español (`es`)、Français (`fr`)** 完整界面、托盘菜单与提示文本。
- 首次启动自动匹配系统语言，也可随时在设置界面切换。

---

## 三、技术实现简述

- **四级硬件兼容呈现管线**：按硬件支持情况依次选择并自动回退：
  1. `IDXGIDecodeSwapChain`（8-bit SDR NV12 硬件解码表面直显）
  2. `IDXGIFactoryMedia` 原生 `NV12` / `P010` DirectComposition 交换链（支持 MPO 硬件缩放与色彩空间校验）
  3. `ID3D11VideoProcessorBlt`（带视图缓存与 HDR10→SDR 色调映射）
  4. 预编译 DXBC 的通用 D3D11 YUV→RGB 着色器（用于兼容超高分辨率或精简驱动环境）
- **显卡选择与解码兼容性**：支持按主显示器所在适配器选择 GPU（双显卡设备可减少跨卡拷贝，笔记本内屏优先核显）；硬件解码遇到不支持的码流时自动回退至软件 MFT 解码。
- **安装体积与内存结构**：默认附带的 2K 壁纸通过 PE 尾部附加段（Overlay Trailer）封装，不随可执行镜像常驻进程内存；安装时自动解包剥离，常驻守护进程本体约 1.2 MB。
- **Windows 11 桌面层级适配**：运行时自动检测 Windows 11 24H2/25H2 的 `RaisedDesktop` 与传统 `WorkerW` 拓扑结构。

---

## 四、命令行参数

| 命令 | 说明 |
| :--- | :--- |
| `tinyflow.exe` | 启动壁纸引擎并打开设置窗口；若已在运行则唤出设置窗口，关闭窗口后仅保留托盘后台运行 |
| `tinyflow.exe --silent` | 静默启动至系统托盘（开机自启使用，不弹出窗口） |
| `tinyflow.exe --video "D:\a.mp4"` | 切换当前播放的视频壁纸 |
| `tinyflow.exe --optimize "D:\4k.mp4"` | 使用 Media Foundation 生成无音轨、≤1080p/30fps 的 H.264 省电副本 |
| `tinyflow.exe --install` | 用户级安装至 `%LOCALAPPDATA%\TinyFlow`，并注册开始菜单快捷方式与系统卸载项（可附加 `--autostart`） |
| `tinyflow.exe --uninstall` | 停止后台进程并清理开机自启、快捷方式、注册表卸载项与安装目录 |
| `tinyflow.exe --self-test "D:\a.mp4"` | 输出硬件解码、色彩空间、呈现路径与显存回收等诊断信息 |

> **卸载方式**：已安装版本可在 **Windows 设置 → 应用 → 安装的应用 → TinyFlow → 卸载** 中移除，或执行 `tinyflow.exe --uninstall`。

---

## 五、常见问题（FAQ）

- **首次运行弹出 Windows SmartScreen 提示**
  开源构建未签名商业代码证书，可点击「更多信息 → 仍要运行」，或通过 `SHA256SUMS.txt` 校验文件完整性，也可自行拉取源码通过 `cargo build --release --locked` 编译。
- **如何查看当前使用的显卡与渲染路径**
  打开设置窗口 → 进入 **「系统」** 页，可查看当前绑定显卡、桌面拓扑、渲染路径、硬解状态以及内存/显存占用。
- **部分高码率 4K 视频占用偏高怎么办**
  在 **「壁纸」** 页右键对应视频卡片，可生成「同码率低显存优化副本」或较低分辨率的省电副本（`720p / 1080p / 2K`）。

## 开发者

- **fUrUa**
- **搞哥毛哥首席大技霸**

## License

MIT
