use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIDevice3, IDXGIFactory6,
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_MINIMUM_POWER,
    DXGI_GPU_PREFERENCE_UNSPECIFIED,
};
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};

/// Shared GPU + Media Foundation DXGI + DirectComposition context.
/// Preferentially binds to the lowest-power adapter (iGPU) to keep dGPU in D3cold.
pub struct GpuContext {
    pub factory: IDXGIFactory6,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub dxgi_manager: IMFDXGIDeviceManager,
    pub dcomp: IDCompositionDevice,
    pub adapter_name: String,
    pub is_low_power_gpu: bool,
}

// COM objects here are multithread-protected (ID3D11Multithread + IMFDXGIDeviceManager + DComp).
unsafe impl Send for GpuContext {}
unsafe impl Sync for GpuContext {}

impl GpuContext {
    pub fn new(prefer_igpu: bool) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;

            let pref = if prefer_igpu {
                DXGI_GPU_PREFERENCE_MINIMUM_POWER
            } else {
                DXGI_GPU_PREFERENCE_UNSPECIFIED
            };

            let mut chosen_adapter: Option<IDXGIAdapter1> = None;
            let mut adapter_name = String::from("Default GPU");
            let mut is_low_power_gpu = prefer_igpu;

            for i in 0..8u32 {
                let Ok(adapter) = factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, pref) else {
                    break;
                };
                if let Ok(desc) = adapter.GetDesc1() {
                    if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                        continue;
                    }
                    let len = desc
                        .Description
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(desc.Description.len());
                    adapter_name = String::from_utf16_lossy(&desc.Description[..len]);
                    // Heuristic indicator for diagnostics: Intel/AMD integrated or min-power rank 0
                    let lower = adapter_name.to_ascii_lowercase();
                    is_low_power_gpu = prefer_igpu
                        || lower.contains("intel")
                        || lower.contains("radeon(tm) graphics")
                        || desc.DedicatedVideoMemory < 512 * 1024 * 1024;
                    chosen_adapter = Some(adapter);
                    break;
                }
            }

            let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            let mut device = None;
            let mut context = None;

            let adapter_base: Option<IDXGIAdapter> = chosen_adapter
                .as_ref()
                .and_then(|a| a.cast::<IDXGIAdapter>().ok());

            D3D11CreateDevice(
                adapter_base.as_ref(),
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;

            let device = device.unwrap();
            let context = context.unwrap();

            // Required for concurrent D3D11VA decode + DComp/VPBlt usage.
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let mut reset_token = 0u32;
            let mut dxgi_manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)?;
            let dxgi_manager = dxgi_manager.unwrap();
            dxgi_manager.ResetDevice(&device, reset_token)?;

            let dxgi_device: IDXGIDevice = device.cast()?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;

            Ok(Self {
                factory,
                device,
                context,
                dxgi_manager,
                dcomp,
                adapter_name,
                is_low_power_gpu,
            })
        }
    }

    /// Returns true if the D3D11 device has been removed/reset (driver TDR, Modern Standby, dock swap).
    pub fn is_device_lost(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }

    /// Reclaims unreferenced DXGI/D3D11VA driver caches and trims process working set
    /// without clearing active pipeline state (safe during video switches and multi-monitor playback).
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
