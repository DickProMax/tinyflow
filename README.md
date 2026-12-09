# TinyFlow

> 面向 **Windows 11** 的极致省电、零外部依赖视频动态壁纸引擎（纯 Rust + Win32 / Media Foundation / DirectComposition，单文件约 **550 KB**）。

[![Platform](https://img.shields.io/badge/Windows-11%2022H2--25H2-0078D4?logo=windows11)](https://github.com/DickProMax/tinyflow/releases)
[![Release](https://img.shields.io/github/v/release/DickProMax/tinyflow?label=Download)](https://github.com/DickProMax/tinyflow/releases/latest)
[![Zero Dependencies](https://img.shields.io/badge/Dependencies-Zero%20DLLs-22c55e)](#为什么这么省电)
[![License](https://img.shields.io/badge/License-MIT-blue)](https://github.com/DickProMax/tinyflow)

---

## 一、下载与安装引导

TinyFlow 采用 **单文件自安装架构**（绿色免安装 + 内置规范安装与系统标准卸载），无需管理员权限，也无需安装 FFmpeg、mpv、WebView2、.NET 或 VC++ 运行时。

### 方式 1：直接下载单文件（最简单 · 推荐）

1. 前往 [**Releases 最新版本页**](https://github.com/DickProMax/tinyflow/releases/latest)，下载 **`tinyflow-x86_64-windows.exe`**（仅约 550 KB）。
2. 直接双击运行：
   - **首次运行**会自动弹出紧凑型 Win11 Mica 引导界面，**直接把本地 MP4 / MOV / MKV / WebM 视频拖进窗口**即可立即播放。
   - 若从「下载」文件夹运行，顶部会提示 **「一键安装」**，点击即可安装到 `%LOCALAPPDATA%\TinyFlow\tinyflow.exe`，同时自动创建 **开始菜单快捷方式** 与 **Windows「应用和功能」标准卸载项**。

### 方式 2：PowerShell 一行命令安装 / 升级（极客推荐）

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

## 二、首次上手 3 步走

1. **导入壁纸**：在自动弹出的 **「壁纸」** 页点击 **「+ 导入视频」** 或直接把本地视频拖入窗口（支持多屏独立指定不同壁纸或全屏同步）。
2. **微调省电策略（可选）**：切换到 **「播放与节能」** 页，默认已开启最优组合（30fps 上限 + 智能单屏拼贴遮挡暂停 + 全屏游戏立即释放显存 + 15 秒遮挡深度休眠 + 拔电降帧 20fps + 优先核显 + Win11 EcoQoS 小核调度）。
3. **关窗即 0 内存**：配置完毕直接关闭设置窗口——设置界面是独立的 `--settings` 短命进程，关窗后 Windows 内核立刻回收 **100% UI 内存**；日后随时点击右下角系统托盘图标即可再次呼出。

---

## 三、命令行与维护指南

| 命令 | 说明 |
| :--- | :--- |
| `tinyflow.exe` | 启动后台常驻守护进程（首次无配置自动拉起设置引导，之后静默驻留托盘） |
| `tinyflow.exe --settings` | 单独呼出 Win11 Mica 可视化设置窗口（关窗即退出） |
| `tinyflow.exe --video "D:\a.mp4"` | 命令行切换壁纸（后台运行中实时热重载） |
| `tinyflow.exe --install` | 免管理员安装至 `%LOCALAPPDATA%\TinyFlow`，创建开始菜单快捷方式与系统卸载项（可加 `--autostart`） |
| `tinyflow.exe --uninstall` | 完整卸载：优雅停止后台进程、清理开机自启、开始菜单快捷方式、卸载注册表与程序本体 |
| `tinyflow.exe --self-test "D:\a.mp4"` | 运行硬件解码 / MPO / 显存回收自检诊断 |

> **通过系统卸载**：规范安装后，也可直接在 **Windows 设置 → 应用 → 安装的应用 → TinyFlow → 卸载**，或在设置界面 **「系统与诊断」** 页双击 **「卸载 TinyFlow」** 一键清理。

---

## 四、为什么这么省电？

- **三层递进硬件呈现管线**（复刻 Chromium `SwapChainPresenter` 思路）：
  1. `IDXGIDecodeSwapChain`（DPB 纹理数组零拷贝 MPO）
  2. `IDXGIFactoryMedia::CreateSwapChainForCompositionSurfaceHandle`（原生 `DXGI_FORMAT_NV12` + `CopySubresourceRegion` + `DirectComposition` 硬件缩放 **MPO**，零 YUV→RGB 转换与 3D 着色器，3K/4K 屏大幅节省交换链显存）
  3. `ID3D11VideoProcessorBlt` + Flip Composition SwapChain（通用固定管线兜底）
- **物理禁用音频管线**：`IMFSourceReader` 只勾选首条视频流，永不初始化音频解码器与 WASAPI 会话。
- **深度笔记本与游戏零影响**：
  - `DXGI_GPU_PREFERENCE_MINIMUM_POWER` 优先锁定核显，避免唤醒独显（保持 D3cold）。
  - Win11 **EcoQoS** 锁定 E-Core 小核调度，绝不调用 `timeBeginPeriod(1)` 破坏系统 15.6ms 时钟合并。
  - `SetWinEventHook` + `DWMWA_CLOAKED` + `HRGN` 单屏精确遮挡（连多窗口拼贴也能精准识别），全屏游戏与长时遮挡自动销毁解码器并调用 `IDXGIDevice3::Trim()` + 工作集裁剪，休眠态常驻内存约 **5 MB**、显存归零。
- **原生适配 Windows 11 24H2 / 25H2**：运行时自动探测 `RaisedDesktop` 与传统 `WorkerW` 双拓扑，支持 `explorer.exe` 重启自愈与多屏热插拔。

---

## 五、常见问题（FAQ）

- **首次运行出现 Windows SmartScreen 提示怎么办？**
  开源个人构建未购买商业 EV 代码签名证书，首次运行点击「更多信息 → 仍要运行」即可；也可通过 `SHA256SUMS.txt` 校验或自行 `cargo build --release` 从源码编译。
- **如何确认当前真的走上了核显 + MPO 低功耗路径？**
  点击托盘打开设置 → 切到 **「系统与诊断」** 页，直接查看实时遥测卡片中的 **绑定显卡**、**桌面拓扑（`24H2+ Raised`）**、**呈现路径（`MPO Native NV12`）**、**D3D11VA 硬解** 与 **工作集内存**。
- **视频壁纸有轻微循环顿挫怎么办？**
  TinyFlow 采用零预缓冲直接尾帧回绕以保持极低内存占用；建议选用首尾帧对齐的 H.264/HEVC MP4（24–30fps 最佳，无音轨更轻量）。

## License

MIT
