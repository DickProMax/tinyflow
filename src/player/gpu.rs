use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice};
use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter, IDXGIAdapter1, IDXGIAdapter3, IDXGIDevice, IDXGIDevice1,
    IDXGIDevice3, IDXGIFactory6, IDXGIOutput6, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
    DXGI_GPU_PREFERENCE_MINIMUM_POWER, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};

/// Shared GPU + Media Foundation DXGI + DirectComposition context.
///
/// Cross-machine reliability & zero-VRAM-duplication guarantees:
/// 1. **Display-Affinity Smart Binding**: Preferentially binds to the hardware GPU physically
///    driving the primary monitor! On single-screen Optimus laptops, the internal panel sits on
///    the iGPU (keeping dGPU in D3cold); on gaming laptops with an external 4K primary monitor
///    wired directly to the dGPU (or desktops with both iGPU + dGPU), binding the display-owning
///    adapter eliminates cross-PCIe 4K frame copies, halves total VRAM usage, and unlocks true
///    hardware MPO overlays!
/// 2. **4-Stage Progressive Device Fallback**:
///    - Stage 1: Display-owning / preferred hardware adapter with `BGRA | VIDEO_SUPPORT`
///    - Stage 2: Any secondary hardware adapter with `BGRA | VIDEO_SUPPORT`
///    - Stage 3: Hardware adapter with `BGRA_SUPPORT` only (for stripped/VM/legacy drivers lacking D3D11 Video)
///    - Stage 4: `D3D_DRIVER_TYPE_WARP` SIMD software rasterizer so TinyFlow never fails to launch on any PC.
pub struct GpuContext {
    pub factory: IDXGIFactory6,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub dxgi_manager: IMFDXGIDeviceManager,
    pub dcomp: IDCompositionDevice,
    adapter3: Option<IDXGIAdapter3>,
    pub adapter_name: String,
    pub is_low_power_gpu: bool,
    pub has_video_support: bool,
    is_hdr_display: AtomicBool,
}

// COM objects here are multithread-protected (ID3D11Multithread + IMFDXGIDeviceManager + DComp).
unsafe impl Send for GpuContext {}
unsafe impl Sync for GpuContext {}

struct AdapterCandidate {
    adapter: IDXGIAdapter1,
    name: String,
    is_low_power: bool,
    owns_primary_output: bool,
    primary_is_hdr: bool,
}

impl GpuContext {
    pub fn new(prefer_igpu: bool) -> Result<Self> {
        let primary_rc = crate::desktop::primary_monitor().map(|m| m.rect);
        Self::new_for_display(prefer_igpu, primary_rc)
    }

    pub fn new_for_display(prefer_igpu: bool, primary_rect: Option<RECT>) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;

            let pref = if prefer_igpu {
                DXGI_GPU_PREFERENCE_MINIMUM_POWER
            } else {
                DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE
            };

            let mut candidates: Vec<AdapterCandidate> = Vec::new();
            for i in 0..8u32 {
                let Ok(adapter) = factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, pref) else {
                    break;
                };
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                    continue;
                }
                let len = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len]);
                let lower = name.to_ascii_lowercase();
                let is_low_power = (prefer_igpu && i == 0)
                    || lower.contains("intel")
                    || lower.contains("radeon(tm) graphics")
                    || desc.DedicatedVideoMemory < 512 * 1024 * 1024;

                let (owns_primary_output, primary_is_hdr) =
                    probe_adapter_primary_output(&adapter, primary_rect);

                candidates.push(AdapterCandidate {
                    adapter,
                    name,
                    is_low_power,
                    owns_primary_output,
                    primary_is_hdr,
                });
            }

            // In default eco/auto mode (`prefer_igpu`), prioritize the hardware GPU physically
            // driving the primary display so 4K frames never suffer cross-adapter PCIe copies
            // or duplicate iGPU+dGPU VRAM allocations!
            if prefer_igpu {
                candidates.sort_by_key(|c| !c.owns_primary_output);
            }

            let feature_levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];

            #[allow(clippy::type_complexity)]
            let mut created: Option<(
                ID3D11Device,
                ID3D11DeviceContext,
                Option<IDXGIAdapter1>,
                String,
                bool,
                bool,
                bool,
            )> = None;

            // Stages 1 & 2: Try hardware adapters with full D3D11VA `VIDEO_SUPPORT`
            let video_flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            for cand in &candidates {
                if let Some((dev, ctx)) =
                    try_create_d3d11(Some(&cand.adapter), video_flags, &feature_levels)
                {
                    created = Some((
                        dev,
                        ctx,
                        Some(cand.adapter.clone()),
                        cand.name.clone(),
                        cand.is_low_power,
                        true,
                        cand.primary_is_hdr,
                    ));
                    break;
                }
            }

            // Stage 3: Fallback without `D3D11_CREATE_DEVICE_VIDEO_SUPPORT` (legacy/VM/basic drivers)
            if created.is_none() {
                for cand in &candidates {
                    if let Some((dev, ctx)) = try_create_d3d11(
                        Some(&cand.adapter),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        &feature_levels,
                    ) {
                        created = Some((
                            dev,
                            ctx,
                            Some(cand.adapter.clone()),
                            cand.name.clone(),
                            cand.is_low_power,
                            false,
                            cand.primary_is_hdr,
                        ));
                        break;
                    }
                }
            }

            // Stage 4: Ultimate universal fallback (`WARP` software rasterizer — works on headless/safe-mode PCs)
            let (device, context, chosen_adapter, adapter_name, is_low_power_gpu, has_video_support, is_hdr_display) =
                match created {
                    Some(t) => t,
                    None => {
                        let mut dev = None;
                        let mut ctx = None;
                        D3D11CreateDevice(
                            None,
                            D3D_DRIVER_TYPE_WARP,
                            None,
                            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                            Some(&feature_levels),
                            D3D11_SDK_VERSION,
                            Some(&mut dev),
                            None,
                            Some(&mut ctx),
                        )?;
                        (
                            dev.unwrap(),
                            ctx.unwrap(),
                            None,
                            String::from("Microsoft Basic Render (WARP)"),
                            true,
                            false,
                            false,
                        )
                    }
                };

            // Required for concurrent D3D11VA decode + DComp/VPBlt usage.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let mut reset_token = 0u32;
            let mut dxgi_manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)?;
            let dxgi_manager = dxgi_manager.unwrap();
            if has_video_support {
                let _ = dxgi_manager.ResetDevice(&device, reset_token);
            }

            let dxgi_device: IDXGIDevice = device.cast()?;
            // Lock DXGI frame latency queue to 1 (down from default 3): slashes hidden driver
            // command-buffer/staging VRAM and cuts presentation latency across all GPU vendors.
            if let Ok(dxgi1) = device.cast::<IDXGIDevice1>() {
                let _ = dxgi1.SetMaximumFrameLatency(1);
            }
            let adapter3 = chosen_adapter
                .as_ref()
                .and_then(|a| a.cast::<IDXGIAdapter3>().ok())
                .or_else(|| {
                    dxgi_device
                        .GetAdapter()
                        .ok()
                        .and_then(|a| a.cast::<IDXGIAdapter3>().ok())
                });
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;

            Ok(Self {
                factory,
                device,
                context,
                dxgi_manager,
                dcomp,
                adapter3,
                adapter_name,
                is_low_power_gpu,
                has_video_support,
                is_hdr_display: AtomicBool::new(is_hdr_display),
            })
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) fn is_intel_adapter(&self) -> bool {
        self.adapter3.as_ref()
            .and_then(|adapter| unsafe { adapter.GetDesc1().ok() })
            .is_some_and(|desc| desc.VendorId == 0x8086)
    }

    pub fn is_hdr_display(&self) -> bool {
        self.is_hdr_display.load(Ordering::Relaxed)
    }

    /// Refreshes whether the primary monitor currently has Windows HDR (Advanced Color PQ) active
    /// (e.g. after the user toggles `Win+Alt+B` live).
    pub fn refresh_hdr_status(&self, primary_rect: Option<RECT>) {
        if let Some(ref a3) = self.adapter3 {
            if let Ok(a1) = a3.cast::<IDXGIAdapter1>() {
                let (owns, hdr) = unsafe { probe_adapter_primary_output(&a1, primary_rect) };
                if owns {
                    self.is_hdr_display.store(hdr, Ordering::Relaxed);
                }
            }
        }
    }

    /// Queries exact per-process GPU memory usage (Dedicated VRAM + UMA Shared GPU memory) in MiB
    /// via `IDXGIAdapter3::QueryVideoMemoryInfo`.
    pub fn current_vram_mb(&self) -> f32 {
        let Some(ref a3) = self.adapter3 else {
            return 0.0;
        };
        unsafe {
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let _ = a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local);
            let _ = a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local);
            let bytes = local.CurrentUsage.saturating_add(non_local.CurrentUsage);
            bytes as f32 / (1024.0 * 1024.0)
        }
    }

    /// Returns true if the D3D11 device has been removed/reset (driver TDR, Modern Standby, dock swap).
    pub fn is_device_lost(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }

    /// Give queued preroll work a chance to complete before submitting another batch.
    /// Older drivers may not expose a completion event. Continue decoding in that case.
    pub(super) fn wait_for_preroll(&self, timeout_ms: u32) -> bool {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Dxgi::IDXGIDevice2;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let Ok(device) = self.device.cast::<IDXGIDevice2>() else {
            return false;
        };
        unsafe {
            let Ok(done) = CreateEventW(None, false, false, None) else {
                return false;
            };
            let queued = device.EnqueueSetEvent(done).is_ok();
            if queued {
                // A timeout still consumes part of the caller's total wait budget.
                let _ = WaitForSingleObject(done, timeout_ms);
            }
            let _ = CloseHandle(done);
            queued
        }
    }

    /// Reclaims unreferenced DXGI/D3D11VA driver caches and trims process working set
    /// without clearing active pipeline state.
    pub fn trim_caches(&self) {
        unsafe {
            self.context.Flush();
            if let Ok(dxgi3) = self.device.cast::<IDXGIDevice3>() {
                dxgi3.Trim();
            }
        }
        crate::player::trim_working_set();
    }

    /// Reclaims cached driver VRAM and trims process working set (called on Hibernate / manual Trim).
    pub fn trim_vram(&self) {
        unsafe {
            self.context.ClearState();
            self.context.Flush();
            if let Ok(dxgi3) = self.device.cast::<IDXGIDevice3>() {
                dxgi3.Trim();
            }
        }
        crate::player::trim_working_set();
    }
}

/// Queries total process GPU memory usage across all hardware adapters WITHOUT creating a D3D11 device
/// (used by `--self-test` to verify true `0.0 MB` VRAM after tearing down `GpuContext` in Deep Sleep).
pub fn query_process_vram_without_device_mb() -> f32 {
    unsafe {
        let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) else {
            return 0.0;
        };
        let mut total_bytes: u64 = 0;
        for i in 0..8u32 {
            let Ok(adapter) = factory.EnumAdapters1(i) else {
                break;
            };
            if let Ok(desc) = adapter.GetDesc1() {
                if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                    continue;
                }
            }
            if let Ok(a3) = adapter.cast::<IDXGIAdapter3>() {
                let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                let _ = a3.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local);
                let _ = a3.QueryVideoMemoryInfo(
                    0,
                    DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
                    &mut non_local,
                );
                total_bytes = total_bytes
                    .saturating_add(local.CurrentUsage)
                    .saturating_add(non_local.CurrentUsage);
            }
        }
        total_bytes as f32 / (1024.0 * 1024.0)
    }
}

unsafe fn try_create_d3d11(
    adapter: Option<&IDXGIAdapter1>,
    flags: D3D11_CREATE_DEVICE_FLAG,
    feature_levels: &[windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL],
) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    let adapter_base: Option<IDXGIAdapter> = adapter.and_then(|a| a.cast::<IDXGIAdapter>().ok());
    let mut device = None;
    let mut context = None;
    D3D11CreateDevice(
        adapter_base.as_ref(),
        D3D_DRIVER_TYPE_UNKNOWN,
        None,
        flags,
        Some(feature_levels),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )
    .ok()?;
    Some((device?, context?))
}

/// Checks whether `adapter` physically drives `primary_rect` and whether Windows HDR (`G2084`)
/// is currently enabled on that output.
unsafe fn probe_adapter_primary_output(
    adapter: &IDXGIAdapter1,
    primary_rect: Option<RECT>,
) -> (bool, bool) {
    let mut idx = 0u32;
    let mut any_output = false;
    let mut any_hdr = false;

    while let Ok(output) = adapter.EnumOutputs(idx) {
        idx += 1;
        let Ok(desc) = output.GetDesc() else {
            continue;
        };
        if !desc.AttachedToDesktop.as_bool() {
            continue;
        }
        any_output = true;
        let is_hdr = output
            .cast::<IDXGIOutput6>()
            .ok()
            .and_then(|o6| o6.GetDesc1().ok())
            .is_some_and(|d1| d1.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
        if is_hdr {
            any_hdr = true;
        }

        if let Some(prc) = primary_rect {
            let orc = desc.DesktopCoordinates;
            if orc.left == prc.left
                && orc.top == prc.top
                && orc.right == prc.right
                && orc.bottom == prc.bottom
            {
                return (true, is_hdr);
            }
        }
    }

    if primary_rect.is_none() && any_output {
        (true, any_hdr)
    } else {
        (false, false)
    }
}
