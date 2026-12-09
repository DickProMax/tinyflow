pub mod decoder;
pub mod gpu;
pub mod presenter;
pub mod transcode;
pub mod worker;

use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, ProcessPowerThrottling, SetProcessInformation,
    SetThreadInformation, SetThreadPriority, ThreadPowerThrottling,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE, THREAD_POWER_THROTTLING_CURRENT_VERSION,
    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_ABOVE_NORMAL,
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

/// Exempts the current active playback worker thread from process-wide EcoQoS E-core clock
/// throttling so 4K/5K high-bitrate hardware decoding & presentation never stall on congested
/// E-cores, while the process itself and sleeping/hibernated states remain 0% CPU EcoQoS.
pub fn configure_player_thread_qos() {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    unsafe {
        let th = GetCurrentThread();
        let _ = SetThreadInformation(
            th,
            ThreadPowerThrottling,
            &state as *const _ as *const _,
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
        let _ = SetThreadPriority(th, THREAD_PRIORITY_ABOVE_NORMAL);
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
