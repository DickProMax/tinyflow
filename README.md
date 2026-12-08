# TinyFlow

面向 **Windows 11** 的极致省电、零外部依赖视频动态壁纸引擎（纯 Rust + Windows 原生 API）。

## 核心设计

- **真·零外部依赖单文件**：仅调用 Windows 11 系统原生 DLL，静态链接 CRT，无需安装 FFmpeg、mpv、WebView2、Electron、.NET 或 VC++ 运行时。
- **零拷贝硬件直解渲染管线**：
  - `IMFSourceReader` 纯视频流解码：物理禁用所有音频流，永不初始化音频解码器与 WASAPI 会话。
  - `D3D11VA` 硬解输出原生 `NV12 / P010` 纹理，采用**三层递进硬件呈现管线**（复刻 Chromium `SwapChainPresenter` 思路）：
    1. `IDXGIDecodeSwapChain`（DPB 纹理数组零拷贝 MPO）
    2. `IDXGIFactoryMedia::CreateSwapChainForCompositionSurfaceHandle`（原生 `DXGI_FORMAT_NV12` + `CopySubresourceRegion` + `DirectComposition` 硬件缩放 MPO，已实测命中 Intel Arc 核显，零着色器、4K 屏显存大降）
    3. `ID3D11VideoProcessorBlt` + Flip Composition SwapChain（通用硬件回退）
  - 直接尾帧回绕循环（无首帧纹理预缓冲），内存维持下限。
- **深度笔记本与游戏零影响节能**：
  - `DXGI_GPU_PREFERENCE_MINIMUM_POWER` 优先锁定核显（iGPU），避免唤醒独显（维持 D3cold）。
  - 启用 Windows 11 **EcoQoS** 能效调度（锁定 E-Core 小核），严禁调用 `timeBeginPeriod(1)` 破坏系统时钟合并。
  - 事件驱动（`SetWinEventHook` + `DWMWA_CLOAKED` + `HRGN` 区域减法）单屏精确遮挡检测，支持多窗口拼贴识别与虚拟桌面过滤。
  - 四级状态机：`Active` → `EcoThrottled`（电池降帧并保持 1.0x 原速）→ `Paused`（瞬时暂停）→ `Hibernated`（全屏游戏 / 锁屏 / 息屏 / 长时遮挡释放解码器与交换链，调用 `IDXGIDevice3::Trim()` + 工作集裁剪彻底归还显存与内存）。
- **原生适配 Windows 11 24H2 / 25H2**：运行时双拓扑自动探测（`RaisedDesktop` 与传统 `WorkerW`），支持多屏负坐标布局、PerMonitorV2 DPI 与 `explorer.exe` 重启自愈。
- **零常驻可视化设置（`--settings` 独立进程）**：单文件双模式启动，Win11 原生 **DWM Mica + Direct2D / DirectWrite** 按需事件重绘 4 页签界面，支持拖拽 MP4 导入、Shell 异步封面画廊与实时 MPO/显卡/内存诊断；**关闭设置窗口即进程退出，后台 0 UI 内存占用**。

## 使用方式

```powershell
# 启动后台守护进程（静默驻留托盘；左键点击托盘打开可视化设置）
.\tinyflow.exe

# 单独打开可视化设置面板
.\tinyflow.exe --settings

# 命令行直接切换视频壁纸（若后台已运行则实时热更新）
.\tinyflow.exe --video "D:\Videos\wallpaper.mp4"

# 运行硬件解码 / MPO / 显存回收自检诊断
.\tinyflow.exe --self-test "D:\Videos\wallpaper.mp4"
```

## 从源码构建

前置仅需 Rust MSVC 工具链与 Windows 11 SDK：

```powershell
cargo test
cargo build --release
```

产物为单文件 `target\x86_64-pc-windows-msvc\release\tinyflow.exe`。

## License

MIT
