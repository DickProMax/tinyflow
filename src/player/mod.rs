pub mod decoder;
pub mod gpu;
pub mod presenter;
pub mod transcode;
pub mod worker;

use crate::config::PlaybackMode;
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

/// Project-wide total footprint ceiling (`RAM + VRAM` in MiB).
/// While a wallpaper stays within this 256 MiB budget, TinyFlow prioritizes visual quality,
/// zero-hitch frame pacing, and instant desktop continuity over aggressive resource eviction;
/// once a heavy asset exceeds 256 MiB (or on fullscreen games / lock / display-off), strict
/// reclamation automatically engages to bring footprint back under budget or to 0 MB VRAM.
pub const MEMORY_BUDGET_MB: f32 = 256.0;

/// Chooses the `Paused` decoder retention grace window before evicting `VideoDecoder`:
/// - Within the 256 MiB budget: keep the decoder warm for `10s` so brief Alt+Tab / messaging
///   returns to the exact same frame with 0ms reopen latency and zero keyframe jump.
/// - In Low Usage mode or above 256 MiB: evict rapidly after `1.2s` to reclaim DPB memory immediately.
pub fn choose_pause_grace_ms(mode: PlaybackMode, footprint_mb: f32) -> u64 {
    if mode == PlaybackMode::LowUsage || footprint_mb > MEMORY_BUDGET_MB {
        1_200
    } else {
        10_000
    }
}

/// Chooses the delay before tearing down `GpuContext` + `MFShutdown()` (Zero-VRAM Deep Sleep):
/// - Urgent triggers (fullscreen games, blacklisted apps, lock, display-off, sleep): `1.2s`.
/// - Over-budget heavy wallpapers (`> 256 MiB`): `2.5s`.
/// - Normal window occlusion within budget (`<= 256 MiB`): `30s` (keeps warm ~13 MB GPU/host
///   at 0% CPU/GPU so returning to desktop transitions instantaneously without cold rebuild).
pub fn choose_deep_sleep_delay_ms(urgent: bool, footprint_mb: f32) -> u32 {
    if urgent {
        1_200
    } else if footprint_mb > MEMORY_BUDGET_MB {
        2_500
    } else {
        30_000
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_budget_tiers_prioritize_continuity_under_256mb_and_reclaim_above() {
        assert_eq!(choose_pause_grace_ms(PlaybackMode::LowUsage, 120.0), 1_200);
        assert_eq!(choose_pause_grace_ms(PlaybackMode::HighFidelity, 120.0), 10_000);
        assert_eq!(choose_pause_grace_ms(PlaybackMode::Balanced, 256.0), 10_000);
        assert_eq!(choose_pause_grace_ms(PlaybackMode::Balanced, 256.1), 1_200);

        assert_eq!(choose_deep_sleep_delay_ms(true, 80.0), 1_200);
        assert_eq!(choose_deep_sleep_delay_ms(false, 160.0), 30_000);
        assert_eq!(choose_deep_sleep_delay_ms(false, 280.0), 2_500);
    }
}
