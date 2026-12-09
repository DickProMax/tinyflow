pub mod decoder;
pub mod gif_decoder;
pub mod gpu;
pub mod presenter;
pub mod probe;
pub mod transcode;
pub mod worker;

use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    NoVideo,
    Active,
    EcoThrottled,
    Paused,
    Hibernated,
}

impl PlaybackState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NoVideo => "NoVideo",
            Self::Active => "Active",
            Self::EcoThrottled => "EcoThrottled",
            Self::Paused => "Paused",
            Self::Hibernated => "Hibernated",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderPath {
    Idle,
    DecodeSwapChainMpo,
    Nv12DirectMpo,
    VideoProcessorBlt,
}

impl RenderPath {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::DecodeSwapChainMpo => "MPO DecodeSwapChain (Zero-Copy)",
            Self::Nv12DirectMpo => "MPO Native NV12 (Zero-Shader)",
            Self::VideoProcessorBlt => "D3D11 VideoProcessorBlt",
        }
    }
}

/// Enables or disables Windows 11 EcoQoS (Efficiency Mode / E-core scheduling).
pub fn set_eco_qos(enable: bool) -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
    };
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
        .is_ok()
    }
}

/// Returns current process Working Set memory usage in MiB.
pub fn current_working_set_mb() -> f32 {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .as_bool()
        {
            pmc.WorkingSetSize as f32 / (1024.0 * 1024.0)
        } else {
            0.0
        }
    }
}

/// Prompts Windows to reclaim unreferenced resident pages from this process's working set
/// (e.g. after dropping a previous Media Foundation decoder or finishing frame-0 BMP sync).
pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}
