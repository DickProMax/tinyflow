# TinyFlow

面向 **Windows 11** 的极致省电、零外部依赖视频动态壁纸引擎（纯 Rust + Windows 原生 API）。

## 核心特性

- **零外部依赖单文件**：仅依赖系统自带 Windows 11 组件，无 FFmpeg/mpv DLL、无 WebView2/Electron、无 .NET/VC++ 运行时。
- **硬件直解零拷贝渲染**：`IMFSourceReader` 纯视频流（物理禁用音频管线与 WASAPI）+ `D3D11VA` 硬解输出原生 `NV12` → 优先 `IDXGIDecodeSwapChain` + DirectComposition **MPO 硬件叠加层**，自动兜底 `ID3D11VideoProcessorBlt` + Flip Composition SwapChain，全程不唤醒 3D 着色器。
- **深度笔记本节能**：
  - `DXGI_GPU_PREFERENCE_MINIMUM_POWER` 优先锁定核显，避免唤醒独显（维持 D3cold）。
  - Windows 11 EcoQoS（能效模式 / 小核调度），严禁调用 `timeBeginPeriod(1)`。
  - 四级事件驱动状态机（`Active` → `EcoThrottled` → `Paused` → `Hibernated`），全屏游戏与长时遮挡自动释放解码器并调用 `IDXGIDevice3::Trim()` 归还显存。
  - 基于 `SetWinEventHook` + `DWMWA_CLOAKED` + `HRGN` 的单屏精确遮挡检测（多窗口拼贴也能精准识别）。
- **原生适配 Windows 11 24H2+**：运行时双拓扑自动探测（`RaisedDesktop` 与传统 `WorkerW` 拓扑），支持 `explorer.exe` 重启自愈与多屏热插拔。
- **零常驻可视化设置**：单文件双模式（`tinyflow.exe --settings`），Win11 原生 DWM Mica + Direct2D/DirectWrite 按需重绘界面，关闭设置窗口即彻底释放全部 UI 内存。

## 构建

```powershell
cargo build --release
```

生成单文件位于 `target\x86_64-pc-windows-msvc\release\tinyflow.exe`。
