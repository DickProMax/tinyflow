pub mod decoder;
pub mod gpu;
pub mod presenter;
pub mod transcode;
pub mod worker;

use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, ProcessMemoryPriority, ProcessPowerThrottling,
    SetProcessInformation, SetThreadInformation, SetThreadPriority, ThreadPowerThrottling,
    MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL,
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
    UniversalShaderBlt,
}

impl RenderPath {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::DecodeSwapChainMpo => "MPO DecodeSwapChain (Zero-Copy)",
            Self::Nv12DirectMpo => "MPO Native NV12 (Zero-Shader)",
            Self::VideoProcessorBlt => "D3D11 VideoProcessorBlt",
            Self::UniversalShaderBlt => "D3D11 Universal Shader",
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

/// Lowers the daemon's page retention priority (`MEMORY_PRIORITY_LOW`) so Windows Memory Manager
/// immediately recycles transient MP4 demux/file-cache pages instead of accumulating them in the
/// resident Working Set during high-bitrate continuous loop playback.
pub fn set_low_memory_priority() -> bool {
    let info = MEMORY_PRIORITY_INFORMATION {
        MemoryPriority: MEMORY_PRIORITY_LOW,
    };
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessMemoryPriority,
            &info as *const _ as *const _,
            std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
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
