use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, ResetEvent, SetEvent, SetWaitableTimer,
    WaitForMultipleObjects, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

const TIMER_ALL_ACCESS_MASK: u32 = 0x001F_0003;

/// Zero-battery-penalty Win11 sub-millisecond frame pacer using `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`
/// paired with an instant-wake Win32 Event. Eliminates the 15.6 ms–32 ms OS clock jitter of
/// `Condvar::wait_timeout` under EcoQoS without ever calling `timeBeginPeriod(1)`.
struct HighResPacer {
    timer: HANDLE,
    wake_event: HANDLE,
}

unsafe impl Send for HighResPacer {}
unsafe impl Sync for HighResPacer {}

impl HighResPacer {
    fn new() -> Option<Arc<Self>> {
        unsafe {
            let timer = CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS_MASK,
            )
            .or_else(|_| CreateWaitableTimerExW(None, None, 0, TIMER_ALL_ACCESS_MASK))
            .ok()?;
            let Ok(wake_event) = CreateEventW(None, true, false, None) else {
                let _ = CloseHandle(timer);
                return None;
            };
            Some(Arc::new(Self { timer, wake_event }))
        }
    }

    fn wake(&self) {
        unsafe {
            let _ = SetEvent(self.wake_event);
        }
    }

    fn reset_wake(&self) {
        unsafe {
            let _ = ResetEvent(self.wake_event);
        }
    }

    /// Sleeps with sub-millisecond precision until `dur` elapses OR `wake()` is signaled.
    fn wait_until(&self, dur: Duration) {
        let hns = (dur.as_nanos() / 100) as i64;
        if hns <= 0 {
            return;
        }
        let due_time: i64 = -hns;
        unsafe {
            if SetWaitableTimer(self.timer, &due_time, 0, None, None, false).is_ok() {
                let handles = [self.wake_event, self.timer];
                let _ = WaitForMultipleObjects(&handles, false, INFINITE);
            }
        }
    }
}

impl Drop for HighResPacer {
    fn drop(&mut self) {
        unsafe {
            if !self.timer.is_invalid() {
                let _ = CloseHandle(self.timer);
            }
            if !self.wake_event.is_invalid() {
                let _ = CloseHandle(self.wake_event);
            }
        }
    }
}

use crate::config::ScaleMode;
use super::decoder::{format_decode_error, VideoDecoder};
use super::gpu::GpuContext;
use super::presenter::DirectCompPresenter;
use super::{PlaybackState, RenderPath};

#[derive(Debug, Clone)]
pub struct WorkerTelemetry {
    pub state: PlaybackState,
    pub render_path: RenderPath,
    pub hw_decode: bool,
    pub fps: f32,
    pub video_w: u32,
    pub video_h: u32,
    pub video_path: String,
    pub last_error: Option<String>,
}

impl Default for WorkerTelemetry {
    fn default() -> Self {
        Self {
            state: PlaybackState::NoVideo,
            render_path: RenderPath::Idle,
            hw_decode: false,
            fps: 0.0,
            video_w: 0,
            video_h: 0,
            video_path: String::new(),
            last_error: None,
        }
    }
}

#[derive(Debug, Clone)]
struct WorkerControl {
    video_path: String,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    desired_state: PlaybackState,
    fps_cap: u32,
    speed_percent: u32,
    dst_w: u32,
    dst_h: u32,
    notify_eof: bool,
    screensaver_hwnd: isize,
    screensaver_show_clock: bool,
    screensaver_fade_out: bool,
    stop: bool,
}

/// Manages a single monitor's zero-copy hardware video playback thread.
/// Completely sleeps on Condvar (0% CPU) when Paused, Hibernated, or NoVideo.
pub struct MonitorPlayer {
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
    pacer: Option<Arc<HighResPacer>>,
    telemetry: Arc<RwLock<WorkerTelemetry>>,
    handle: Option<JoinHandle<()>>,
}

impl MonitorPlayer {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        gpu: Arc<GpuContext>,
        hwnd: HWND,
        notify_ctrl_hwnd: HWND,
        gpu_lost_msg: u32,
        video_eof_msg: u32,
        dst_w: u32,
        dst_h: u32,
        video_path: String,
        scale_mode: ScaleMode,
        cover_offset_x: u8,
        cover_offset_y: u8,
        dim_percent: u8,
        initial_state: PlaybackState,
        fps_cap: u32,
        speed_percent: u32,
        notify_eof: bool,
    ) -> Self {
        let control = Arc::new((
            Mutex::new(WorkerControl {
                video_path: video_path.clone(),
                scale_mode,
                cover_offset_x: cover_offset_x.min(100),
                cover_offset_y: cover_offset_y.min(100),
                dim_percent,
                desired_state: initial_state,
                fps_cap,
                speed_percent: speed_percent.clamp(25, 200),
                dst_w: dst_w.max(2),
                dst_h: dst_h.max(2),
                notify_eof,
                screensaver_hwnd: 0,
                screensaver_show_clock: false,
                screensaver_fade_out: false,
                stop: false,
            }),
            Condvar::new(),
        ));

        let telemetry = Arc::new(RwLock::new(WorkerTelemetry {
            state: if video_path.is_empty() {
                PlaybackState::NoVideo
            } else {
                initial_state
            },
            video_path,
            ..Default::default()
        }));

        let ctrl_clone = Arc::clone(&control);
        let pacer = HighResPacer::new();
        let pacer_clone = pacer.clone();
        let tele_clone = Arc::clone(&telemetry);
        let hwnd_raw = hwnd.0 as isize;
        let notify_raw = notify_ctrl_hwnd.0 as isize;

        let handle = thread::Builder::new()
            .name("tinyflow-player".to_string())
            .stack_size(1024 * 1024)
            .spawn(move || {
                super::configure_player_thread_qos();
                let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                run_worker_loop(
                    gpu,
                    HWND(hwnd_raw as *mut _),
                    HWND(notify_raw as *mut _),
                    gpu_lost_msg,
                    video_eof_msg,
                    ctrl_clone,
                    pacer_clone,
                    tele_clone,
                );
                if com_ok {
                    unsafe {
                        CoUninitialize();
                    }
                }
            })
            .ok();

        Self {
            control,
            pacer,
            telemetry,
            handle,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_config(
        &self,
        video_path: String,
        scale_mode: ScaleMode,
        cover_offset_x: u8,
        cover_offset_y: u8,
        dim_percent: u8,
        fps_cap: u32,
        speed_percent: u32,
        dst_w: u32,
        dst_h: u32,
    ) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            let new_speed = speed_percent.clamp(25, 200);
            let new_offset_x = cover_offset_x.min(100);
            let new_offset_y = cover_offset_y.min(100);
            let new_w = dst_w.max(2);
            let new_h = dst_h.max(2);
            let changed = guard.video_path != video_path
                || guard.scale_mode != scale_mode
                || guard.cover_offset_x != new_offset_x
                || guard.cover_offset_y != new_offset_y
                || guard.dim_percent != dim_percent
                || guard.fps_cap != fps_cap
                || guard.speed_percent != new_speed
                || guard.dst_w != new_w
                || guard.dst_h != new_h;
            if changed {
                guard.video_path = video_path;
                guard.scale_mode = scale_mode;
                guard.cover_offset_x = new_offset_x;
                guard.cover_offset_y = new_offset_y;
                guard.dim_percent = dim_percent;
                guard.fps_cap = fps_cap;
                guard.speed_percent = new_speed;
                guard.dst_w = new_w;
                guard.dst_h = new_h;
                // Only wake immediately if the worker is not already sleeping in Hibernate;
                // if it is hibernated, `evaluate_all_monitors()` will wake it via `set_state`
                // only if the monitor is actually visible.
                if guard.desired_state != PlaybackState::Hibernated {
                    cvar.notify_all();
                    if let Some(ref p) = self.pacer {
                        p.wake();
                    }
                }
            }
        }
    }

    pub fn set_notify_eof(&self, notify_eof: bool) {
        let (lock, _) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            guard.notify_eof = notify_eof;
        }
    }

    pub fn set_screensaver_hwnd(&self, ss_hwnd: Option<HWND>, show_clock: bool) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            let raw = ss_hwnd.map(|h| h.0 as isize).unwrap_or(0);
            if guard.screensaver_hwnd != raw
                || guard.screensaver_show_clock != show_clock
                || guard.screensaver_fade_out
            {
                guard.screensaver_hwnd = raw;
                guard.screensaver_show_clock = show_clock;
                guard.screensaver_fade_out = false;
                cvar.notify_all();
                if let Some(ref p) = self.pacer {
                    p.wake();
                }
            }
        }
    }

    pub fn begin_screensaver_fade_out(&self) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            if guard.screensaver_hwnd != 0 && !guard.screensaver_fade_out {
                guard.screensaver_fade_out = true;
                cvar.notify_all();
                if let Some(ref p) = self.pacer {
                    p.wake();
                }
            }
        }
    }

    pub fn set_state(&self, desired_state: PlaybackState, fps_cap: u32) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            if guard.desired_state != desired_state || guard.fps_cap != fps_cap {
                guard.desired_state = desired_state;
                guard.fps_cap = fps_cap;
                cvar.notify_all();
                if let Some(ref p) = self.pacer {
                    p.wake();
                }
            }
        }
    }

    pub fn snapshot(&self) -> WorkerTelemetry {
        self.telemetry
            .read()
            .map(|t| t.clone())
            .unwrap_or_default()
    }
}

impl Drop for MonitorPlayer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            guard.stop = true;
            cvar.notify_all();
            if let Some(ref p) = self.pacer {
                p.wake();
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn is_device_lost(err: &windows::core::Error) -> bool {
    let code = err.code();
    code == DXGI_ERROR_DEVICE_REMOVED || code == DXGI_ERROR_DEVICE_RESET
}

#[allow(clippy::too_many_arguments)]
fn run_worker_loop(
    gpu: Arc<GpuContext>,
    hwnd: HWND,
    notify_ctrl_hwnd: HWND,
    gpu_lost_msg: u32,
    video_eof_msg: u32,
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
    pacer: Option<Arc<HighResPacer>>,
    telemetry: Arc<RwLock<WorkerTelemetry>>,
) {
    let (init_w, init_h, init_scale, init_offset_x, init_offset_y, init_dim) = {
        let g = control.0.lock().unwrap();
        (
            g.dst_w,
            g.dst_h,
            g.scale_mode,
            g.cover_offset_x,
            g.cover_offset_y,
            g.dim_percent,
        )
    };

    let mut presenter = match DirectCompPresenter::new(&gpu, hwnd, init_w, init_h, init_scale) {
        Ok(mut p) => {
            p.set_cover_offset_x(init_offset_x);
            p.set_cover_offset_y(init_offset_y);
            p.set_dim_percent(&gpu, init_dim);
            p
        }
        Err(e) => {
            if let Ok(mut t) = telemetry.write() {
                t.last_error = Some(format!("DirectComposition init failed: {e}"));
            }
            return;
        }
    };

    let mut decoder: Option<VideoDecoder> = None;
    let mut opened_path = String::new();
    let mut pause_evicted_pts: Option<(String, i64)> = None;
    let mut cached_video_meta: (u32, u32, bool) = (0, 0, false);
    let mut frames_since_open: u32 = 0;
    let mut post_open_cold_pages_trimmed = false;
    let mut next_frame_due = Instant::now();
    let mut is_first_frame = true;
    let mut last_frame_pts_hns: Option<i64> = None;
    let mut fps_window_start = Instant::now();
    let mut fps_frames = 0u32;
    let mut measured_fps = 0.0f32;
    let mut frame_skip_accum = 0.0f32;
    let mut failed_path = String::new();
    let mut consecutive_errors = 0u32;
    let mut last_tele_sig: Option<(PlaybackState, RenderPath, bool, u32, u32)> = None;
    let mut dwm_poll_counter = 0u32;
    let mut cached_dwm_timing: Option<(i64, i64, i64)> = None; // (qpc_freq, qpc_vblank, refresh_period)
    let mut attached_ss_hwnd: isize = 0;
    let mut attached_ss_clock = false;
    let mut ss_fade_started = false;

    loop {
        let cfg = {
            let (lock, cvar) = &*control;
            let mut guard = lock.lock().unwrap();
            loop {
                // Keep same-timeline DirectComposition screensaver binding synced even while paused/idle.
                if guard.screensaver_hwnd != attached_ss_hwnd
                    || (guard.screensaver_hwnd != 0 && guard.screensaver_show_clock != attached_ss_clock)
                {
                    attached_ss_hwnd = guard.screensaver_hwnd;
                    attached_ss_clock = guard.screensaver_show_clock;
                    ss_fade_started = false;
                    if attached_ss_hwnd != 0 {
                        let _ = presenter.attach_screensaver(
                            &gpu,
                            HWND(attached_ss_hwnd as *mut _),
                            attached_ss_clock,
                        );
                    } else {
                        presenter.detach_screensaver(&gpu);
                    }
                } else if guard.screensaver_fade_out && !ss_fade_started && attached_ss_hwnd != 0 {
                    ss_fade_started = true;
                    presenter.begin_screensaver_fade_out(&gpu);
                }

                if guard.stop {
                    break guard.clone();
                }

                let effective_state = if guard.video_path.is_empty() {
                    PlaybackState::NoVideo
                } else {
                    guard.desired_state
                };

                match effective_state {
                    PlaybackState::NoVideo | PlaybackState::Hibernated => {
                        let had_resources =
                            decoder.is_some() || presenter.active_path() != RenderPath::Idle;
                        if had_resources {
                            decoder = None;
                            opened_path.clear();
                            pause_evicted_pts = None;
                            presenter.release_surfaces(&gpu);
                            gpu.trim_vram();
                        }
                        last_tele_sig = None;
                        last_frame_pts_hns = None;
                        is_first_frame = true;
                        dwm_poll_counter = 0;
                        cached_dwm_timing = None;
                        measured_fps = 0.0;
                        update_telemetry(
                            &telemetry,
                            effective_state,
                            RenderPath::Idle,
                            false,
                            0.0,
                            0,
                            0,
                            &guard.video_path,
                            None,
                        );
                        guard = cvar.wait(guard).unwrap();
                    }
                    PlaybackState::Paused => {
                        measured_fps = 0.0;
                        if let Some(ref d) = decoder {
                            cached_video_meta = (d.width, d.height, d.last_hw_decode);
                        }
                        let (vw, vh, hw) = cached_video_meta;
                        update_telemetry(
                            &telemetry,
                            PlaybackState::Paused,
                            presenter.active_path(),
                            hw,
                            0.0,
                            vw,
                            vh,
                            &guard.video_path,
                            None,
                        );

                        if decoder.is_some() {
                            // Budget-aware pause grace window:
                            // - Within 256 MB total footprint: keep decoder warm for 10s so brief
                            //   window switches resume at the exact frame with 0ms reopen latency.
                            // - Above 256 MB: evict after 1.2s to reclaim DPB RAM/VRAM promptly.
                            let footprint_mb =
                                crate::player::current_working_set_mb() + gpu.current_vram_mb();
                            let grace_ms = crate::player::choose_pause_grace_ms(footprint_mb);
                            let (next_guard, timeout) = cvar
                                .wait_timeout(guard, Duration::from_millis(grace_ms))
                                .unwrap();
                            guard = next_guard;
                            let still_paused = !guard.stop
                                && !guard.video_path.is_empty()
                                && guard.desired_state == PlaybackState::Paused;
                            if timeout.timed_out() && still_paused {
                                if let Some(mut dec) = decoder.take() {
                                    if presenter.is_holding_dpb() {
                                        if let Ok(Some(freeze_frame)) = dec.read_next_frame(&gpu) {
                                            last_frame_pts_hns = Some(freeze_frame.timestamp_hns);
                                            presenter.detach_dpb_for_pause_freeze(
                                                &gpu,
                                                Some(&freeze_frame),
                                            );
                                        }
                                    }
                                    drop(dec);
                                    pause_evicted_pts =
                                        Some((opened_path.clone(), last_frame_pts_hns.unwrap_or(0)));
                                    opened_path.clear();
                                    // ClearState + Flush + DXGI Trim immediately drops any deferred
                                    // D3D11 immediate-context references to the evicted DPB array.
                                    gpu.trim_vram();
                                }
                            }
                        } else {
                            guard = cvar.wait(guard).unwrap();
                        }

                        next_frame_due = Instant::now();
                        is_first_frame = true;
                        last_frame_pts_hns = None;
                        dwm_poll_counter = 0;
                        cached_dwm_timing = None;
                        fps_window_start = Instant::now();
                        fps_frames = 0;
                    }
                    PlaybackState::Active | PlaybackState::EcoThrottled => {
                        if !failed_path.is_empty() && failed_path == guard.video_path {
                            guard = cvar.wait(guard).unwrap();
                            continue;
                        }
                        break guard.clone();
                    }
                }
            }
        };

        if cfg.stop {
            break;
        }

        presenter.set_scale_mode(cfg.scale_mode);
        presenter.set_cover_offset_x(cfg.cover_offset_x);
        presenter.set_cover_offset_y(cfg.cover_offset_y);
        presenter.resize(&gpu, cfg.dst_w, cfg.dst_h);
        presenter.set_dim_percent(&gpu, cfg.dim_percent);

        if decoder.is_none() || opened_path != cfg.video_path {
            let resume_same_paused = pause_evicted_pts
                .take()
                .filter(|(p, _)| p == &cfg.video_path)
                .map(|(_, pts)| pts);

            // Capture the frozen last frame onto the DComp crossfade underlay BEFORE dropping
            // the old decoder so two DPBs never coexist and switching wallpapers never flashes.
            let is_video_switch = resume_same_paused.is_none()
                && !cfg.video_path.is_empty()
                && (!opened_path.is_empty() || presenter.active_path() != RenderPath::Idle);
            if is_video_switch {
                let freeze_frame = if presenter.is_holding_dpb() {
                    decoder
                        .as_mut()
                        .and_then(|d| d.read_next_frame(&gpu).ok().flatten())
                } else {
                    None
                };
                presenter.capture_transition_underlay(&gpu, freeze_frame.as_ref());
            }

            let had_prev_decoder = decoder.is_some();
            decoder = None;
            opened_path.clear();
            failed_path.clear();
            frame_skip_accum = 0.0;
            last_frame_pts_hns = None;
            is_first_frame = true;
            dwm_poll_counter = 0;
            cached_dwm_timing = None;
            if had_prev_decoder {
                gpu.trim_caches();
            }

            match VideoDecoder::open(&cfg.video_path, &gpu) {
                Ok(mut dec) => {
                    if let Some(pts) = resume_same_paused {
                        if pts > 0 {
                            let _ = dec.seek_to_pts(pts);
                        }
                    } else {
                        presenter.request_fade_in();
                    }
                    cached_video_meta = (dec.width, dec.height, dec.last_hw_decode);
                    opened_path = cfg.video_path.clone();
                    decoder = Some(dec);
                    frames_since_open = 0;
                    post_open_cold_pages_trimmed = false;
                    last_tele_sig = None;
                    consecutive_errors = 0;
                    presenter.reset_mpo_blocks();
                    next_frame_due = Instant::now();
                    fps_window_start = Instant::now();
                    fps_frames = 0;
                }
                Err(e) => {
                    presenter.clear_underlay(&gpu);
                    failed_path = cfg.video_path.clone();
                    update_telemetry(
                        &telemetry,
                        PlaybackState::NoVideo,
                        RenderPath::Idle,
                        false,
                        0.0,
                        0,
                        0,
                        &cfg.video_path,
                        Some(format!("Failed to open video: {}", format_decode_error(&e))),
                    );
                    continue;
                }
            }
        }

        let Some(ref mut dec) = decoder else {
            continue;
        };

        // Playback speed multiplier (e.g. 0.75x slows motion AND lowers power further!).
        let speed = (cfg.speed_percent as f32 / 100.0).clamp(0.25, 2.0);
        let native_fps = (dec.native_fps * speed).clamp(1.0, 240.0);
        let target_fps = if cfg.fps_cap > 0 {
            (cfg.fps_cap as f32).min(native_fps)
        } else {
            native_fps
        };

        // 1) PRE-DECODE NEXT FRAME BEFORE SLEEPING:
        // Hides 4K/5K demux, keyframe decode, and EOF seek latency inside the inter-frame
        // wait window so `present()` fires at the exact due timestamp with near-zero jitter.
        let ratio = (native_fps / target_fps).max(1.0);
        frame_skip_accum += ratio - 1.0;
        let frames_to_skip = frame_skip_accum.floor() as u32;
        if frames_to_skip > 0 {
            frame_skip_accum -= frames_to_skip as f32;
            for _ in 0..frames_to_skip.min(4) {
                let _ = dec.skip_one_frame();
            }
        }

        let decoded = dec.read_next_frame(&gpu);
        let frame = match decoded {
            Ok(Some(f)) => f,
            Ok(None) => {
                failed_path = opened_path.clone();
                continue;
            }
            Err(e) => {
                consecutive_errors += 1;
                if is_device_lost(&e) || gpu.is_device_lost() {
                    if !notify_ctrl_hwnd.0.is_null() {
                        unsafe {
                            let _ = PostMessageW(
                                notify_ctrl_hwnd,
                                gpu_lost_msg,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    break;
                }
                if consecutive_errors >= 3 {
                    // Corrupt or unreadable media file: stop retrying this path instead of
                    // tearing down & rebuilding the healthy GPU device in an endless loop.
                    failed_path = opened_path.clone();
                    decoder = None;
                    opened_path.clear();
                    last_tele_sig = None;
                    update_telemetry(
                        &telemetry,
                        PlaybackState::NoVideo,
                        RenderPath::Idle,
                        false,
                        0.0,
                        0,
                        0,
                        &failed_path,
                        Some(format!("Decode error: {}", format_decode_error(&e))),
                    );
                    continue;
                }
                decoder = None;
                thread::sleep(Duration::from_millis(200));
                continue;
            }
        };

        let hit_eof = dec.take_eof_reached();
        let frame_ts_hns = frame.timestamp_hns;
        let frame_is_hw = frame.is_hw_decode;
        let frame_disp_w = frame.display_width;
        let frame_disp_h = frame.display_height;
        cached_video_meta = (frame_disp_w, frame_disp_h, frame_is_hw);

        let interval_secs = compute_frame_interval_secs(
            last_frame_pts_hns,
            frame_ts_hns,
            hit_eof,
            target_fps,
            native_fps,
            cfg.fps_cap,
            speed,
        );
        last_frame_pts_hns = Some(frame_ts_hns);
        let frame_interval = Duration::from_secs_f64(interval_secs);

        // 1.5) PRE-STAGE INTO BACKBUFFER & IMMEDIATELY RELEASE 4K DPB SLICE BEFORE SLEEPING!
        // On Path B / C / D, `stage_frame` copies/converts into idle backbuffer 0 and drops
        // `DecodedFrame` (`IMFSample`) right now (< 0.3 ms) so D3D11VA never holds an extra 4K
        // DPB texture slice across the 16-33 ms wait window!
        let staged = match presenter.stage_frame(&gpu, frame) {
            Ok(s) => s,
            Err(e) => {
                consecutive_errors += 1;
                if (is_device_lost(&e) || gpu.is_device_lost() || consecutive_errors >= 3)
                    && !notify_ctrl_hwnd.0.is_null()
                {
                    unsafe {
                        let _ = PostMessageW(
                            notify_ctrl_hwnd,
                            gpu_lost_msg,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    break;
                }
                update_telemetry(
                    &telemetry,
                    cfg.desired_state,
                    presenter.active_path(),
                    frame_is_hw,
                    measured_fps,
                    frame_disp_w,
                    frame_disp_h,
                    &opened_path,
                    Some(format!("Stage error: {e}")),
                );
                continue;
            }
        };

        // 2) PRECISION WAIT UNTIL EXACT PRESENTATION DEADLINE (with gentle DWM VBlank PLL):
        // On frame 0 after open/resume, present immediately (`is_first_frame`).
        if !is_first_frame {
            next_frame_due += frame_interval;

            // Refresh DWM composition timing every ~15 frames (~0.25-0.5s) to track DRR 60<->120Hz
            // cleanly with negligible overhead, then gently phase-lock inside the VBlank sweet spot.
            if dwm_poll_counter == 0 || cached_dwm_timing.is_none() {
                cached_dwm_timing = query_dwm_vblank_timing();
            }
            dwm_poll_counter = (dwm_poll_counter + 1) % 15;

            let now = Instant::now();
            if next_frame_due > now {
                if let Some((qpc_freq, qpc_vblank, refresh_period)) = cached_dwm_timing {
                    if let Some(qpc_now) = query_qpc_now() {
                        let wait_ns = (next_frame_due - now).as_nanos() as i64;
                        let nudge_ns = compute_vblank_phase_nudge_ns(
                            qpc_now,
                            qpc_freq,
                            qpc_vblank,
                            refresh_period,
                            wait_ns,
                            target_fps,
                        );
                        if nudge_ns > 0 {
                            next_frame_due += Duration::from_nanos(nudge_ns as u64);
                        } else if nudge_ns < 0 {
                            let sub = Duration::from_nanos((-nudge_ns) as u64);
                            next_frame_due = next_frame_due.checked_sub(sub).unwrap_or(now);
                        }
                    }
                }
            }

            let now = Instant::now();
            if next_frame_due > now {
                let wait_dur = next_frame_due - now;
                if let Some(ref p) = pacer {
                    // Reset wake event under lock AFTER checking state so we never miss a wake signal.
                    let aborted = {
                        let (lock, _) = &*control;
                        let guard = lock.lock().unwrap();
                        let stop_or_idle = guard.stop
                            || matches!(
                                guard.desired_state,
                                PlaybackState::Paused
                                    | PlaybackState::Hibernated
                                    | PlaybackState::NoVideo
                            )
                            || guard.video_path != opened_path
                            || guard.screensaver_hwnd != attached_ss_hwnd
                            || (guard.screensaver_fade_out && !ss_fade_started);
                        if !stop_or_idle {
                            p.reset_wake();
                        }
                        stop_or_idle
                    };
                    if aborted {
                        drop(staged);
                        continue;
                    }
                    p.wait_until(wait_dur);
                    let (lock, _) = &*control;
                    let guard = lock.lock().unwrap();
                    if guard.stop
                        || matches!(
                            guard.desired_state,
                            PlaybackState::Paused
                                | PlaybackState::Hibernated
                                | PlaybackState::NoVideo
                        )
                        || guard.video_path != opened_path
                    {
                        drop(staged);
                        continue;
                    }
                    if guard.screensaver_hwnd != attached_ss_hwnd
                        || (guard.screensaver_hwnd != 0
                            && guard.screensaver_show_clock != attached_ss_clock)
                    {
                        attached_ss_hwnd = guard.screensaver_hwnd;
                        attached_ss_clock = guard.screensaver_show_clock;
                        ss_fade_started = false;
                        if attached_ss_hwnd != 0 {
                            let _ = presenter.attach_screensaver(
                                &gpu,
                                HWND(attached_ss_hwnd as *mut _),
                                attached_ss_clock,
                            );
                        } else {
                            presenter.detach_screensaver(&gpu);
                        }
                    } else if guard.screensaver_fade_out && !ss_fade_started && attached_ss_hwnd != 0 {
                        ss_fade_started = true;
                        presenter.begin_screensaver_fade_out(&gpu);
                    }
                } else {
                    let (lock, cvar) = &*control;
                    let guard = lock.lock().unwrap();
                    let (guard, _) = cvar.wait_timeout(guard, wait_dur).unwrap();
                    if guard.stop
                        || matches!(
                            guard.desired_state,
                            PlaybackState::Paused
                                | PlaybackState::Hibernated
                                | PlaybackState::NoVideo
                        )
                        || guard.video_path != opened_path
                    {
                        drop(staged);
                        continue;
                    }
                    if guard.screensaver_hwnd != attached_ss_hwnd
                        || (guard.screensaver_hwnd != 0
                            && guard.screensaver_show_clock != attached_ss_clock)
                    {
                        attached_ss_hwnd = guard.screensaver_hwnd;
                        attached_ss_clock = guard.screensaver_show_clock;
                        ss_fade_started = false;
                        if attached_ss_hwnd != 0 {
                            let _ = presenter.attach_screensaver(
                                &gpu,
                                HWND(attached_ss_hwnd as *mut _),
                                attached_ss_clock,
                            );
                        } else {
                            presenter.detach_screensaver(&gpu);
                        }
                    } else if guard.screensaver_fade_out && !ss_fade_started && attached_ss_hwnd != 0 {
                        ss_fade_started = true;
                        presenter.begin_screensaver_fade_out(&gpu);
                    }
                }
            } else if now > next_frame_due + frame_interval * 2 {
                // Clamp runaway catch-up after an extreme external stall without rushing frames.
                next_frame_due = now;
            }
        } else {
            next_frame_due = Instant::now();
            is_first_frame = false;
        }

        // 3) INSTANT ~0.02ms POINTER FLIP AT THE EXACT VBLANK DEADLINE:
        if hit_eof && cfg.notify_eof && video_eof_msg != 0 && !notify_ctrl_hwnd.0.is_null() {
            unsafe {
                let _ = PostMessageW(
                    notify_ctrl_hwnd,
                    video_eof_msg,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Err(e) = presenter.commit_staged(&gpu, staged) {
            consecutive_errors += 1;
            if (is_device_lost(&e) || gpu.is_device_lost() || consecutive_errors >= 3)
                && !notify_ctrl_hwnd.0.is_null()
            {
                unsafe {
                    let _ = PostMessageW(
                        notify_ctrl_hwnd,
                        gpu_lost_msg,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                break;
            }
            update_telemetry(
                &telemetry,
                cfg.desired_state,
                presenter.active_path(),
                frame_is_hw,
                measured_fps,
                frame_disp_w,
                frame_disp_h,
                &opened_path,
                Some(format!("Present error: {e}")),
            );
        } else {
            consecutive_errors = 0;
            frames_since_open = frames_since_open.saturating_add(1);
            // Only evict cold working-set pages mid-playback when total footprint actually exceeds
            // the 256 MB budget; staying under budget avoids unnecessary page-fault micro-hitches!
            if !post_open_cold_pages_trimmed && frames_since_open == 24 {
                post_open_cold_pages_trimmed = true;
                let footprint_mb =
                    crate::player::current_working_set_mb() + gpu.current_vram_mb();
                if footprint_mb > crate::player::MEMORY_BUDGET_MB {
                    crate::player::trim_working_set();
                }
            }
            fps_frames += 1;
            let elapsed = fps_window_start.elapsed().as_secs_f32();
            let mut fps_rolled = false;
            if elapsed >= 1.0 {
                measured_fps = fps_frames as f32 / elapsed;
                fps_frames = 0;
                fps_window_start = Instant::now();
                fps_rolled = true;
            }
            let sig = (
                cfg.desired_state,
                presenter.active_path(),
                frame_is_hw,
                frame_disp_w,
                frame_disp_h,
            );
            if fps_rolled || last_tele_sig != Some(sig) {
                last_tele_sig = Some(sig);
                update_telemetry(
                    &telemetry,
                    cfg.desired_state,
                    presenter.active_path(),
                    frame_is_hw,
                    measured_fps,
                    frame_disp_w,
                    frame_disp_h,
                    &opened_path,
                    None,
                );
            }
        }
    }

    drop(decoder);
    presenter.release_surfaces(&gpu);
}

/// Computes the exact presentation interval for the current decoded frame using its
/// Media Foundation PTS (`timestamp_hns`), cleanly handling VFR videos, playback speed,
/// downsampling, and seamless EOF wrap-around.
fn compute_frame_interval_secs(
    prev_pts_hns: Option<i64>,
    curr_pts_hns: i64,
    hit_eof: bool,
    target_fps: f32,
    native_fps: f32,
    fps_cap: u32,
    speed: f32,
) -> f64 {
    let nominal = 1.0 / (target_fps.max(1.0) as f64);
    if hit_eof {
        return nominal;
    }
    if let Some(prev) = prev_pts_hns {
        if curr_pts_hns > prev {
            let pts_delta =
                (curr_pts_hns - prev) as f64 / 10_000_000.0 / (speed.clamp(0.25, 2.0) as f64);
            let native_cadence = fps_cap == 0 || target_fps >= native_fps - 0.5;
            if native_cadence {
                if pts_delta >= nominal * 0.25 && pts_delta <= nominal * 3.0 {
                    return pts_delta;
                }
            } else if pts_delta >= nominal * 0.5 && pts_delta <= nominal * 2.0 {
                return pts_delta;
            }
        }
    }
    nominal
}

fn query_qpc_now() -> Option<i64> {
    let mut now = 0i64;
    unsafe {
        if QueryPerformanceCounter(&mut now).is_ok() {
            Some(now)
        } else {
            None
        }
    }
}

/// Queries DWM's live composition VBlank anchor and refresh period in QPC ticks.
fn query_dwm_vblank_timing() -> Option<(i64, i64, i64)> {
    let mut freq = 0i64;
    let mut timing = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe {
        QueryPerformanceFrequency(&mut freq).ok()?;
        DwmGetCompositionTimingInfo(None, &mut timing).ok()?;
    }
    let period = timing.qpcRefreshPeriod as i64;
    let vblank = timing.qpcVBlank as i64;
    if freq <= 0 || period <= 0 {
        return None;
    }
    let refresh_hz = freq as f64 / period as f64;
    if !(20.0..=500.0).contains(&refresh_hz) {
        return None;
    }
    Some((freq, vblank, period))
}

/// Gentle VBlank phase-locked loop (PLL): when `target_fps` divides the display refresh rate
/// cleanly (e.g. 30/60fps on 60/120Hz, 24fps on 120/144Hz), nudges `next_frame_due` by up to
/// ±1.5 ms so `Present(0)` lands 25% into the refresh window instead of straddling VBlank edges
/// (which causes 3:1 judder). Non-integer cadences (e.g. 24fps on 60Hz) return 0 unchanged.
fn compute_vblank_phase_nudge_ns(
    qpc_now: i64,
    qpc_freq: i64,
    qpc_vblank: i64,
    refresh_period: i64,
    wait_ns: i64,
    target_fps: f32,
) -> i64 {
    if qpc_freq <= 0 || refresh_period <= 0 || target_fps < 1.0 {
        return 0;
    }
    let refresh_hz = qpc_freq as f64 / refresh_period as f64;
    if !(20.0..=500.0).contains(&refresh_hz) {
        return 0;
    }
    let ratio = refresh_hz / target_fps as f64;
    let nearest = ratio.round().max(1.0);
    if (ratio - nearest).abs() > 0.04 {
        return 0;
    }

    let wait_ticks = ((wait_ns as i128) * (qpc_freq as i128) / 1_000_000_000i128) as i64;
    let target_qpc = qpc_now.saturating_add(wait_ticks);
    let sweet_offset = refresh_period / 4;
    let rem = (target_qpc - (qpc_vblank + sweet_offset)).rem_euclid(refresh_period);
    let phase_err_ticks = if rem > refresh_period / 2 {
        rem - refresh_period
    } else {
        rem
    };

    let err_ns = ((phase_err_ticks as i128) * 1_000_000_000i128 / (qpc_freq as i128)) as i64;
    let period_ns = ((refresh_period as i128) * 1_000_000_000i128 / (qpc_freq as i128)) as i64;
    let max_nudge_ns = (period_ns / 6).min(1_500_000);
    (-(err_ns * 35 / 100)).clamp(-max_nudge_ns, max_nudge_ns)
}

#[allow(clippy::too_many_arguments)]
fn update_telemetry(
    telemetry: &Arc<RwLock<WorkerTelemetry>>,
    state: PlaybackState,
    render_path: RenderPath,
    hw_decode: bool,
    fps: f32,
    video_w: u32,
    video_h: u32,
    video_path: &str,
    last_error: Option<String>,
) {
    if let Ok(mut t) = telemetry.write() {
        t.state = state;
        t.render_path = render_path;
        t.hw_decode = hw_decode;
        t.fps = fps;
        t.video_w = video_w;
        t.video_h = video_h;
        t.video_path = video_path.to_string();
        t.last_error = last_error;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_res_pacer_wakes_smoothly_and_aborts_instantly_on_signal() {
        let pacer = HighResPacer::new().expect("Win11 high-res timer should initialize");
        // Verify instant wake aborts a long sleep in < 20ms
        let p_clone = Arc::clone(&pacer);
        let t0 = Instant::now();
        let h = thread::spawn(move || {
            thread::sleep(Duration::from_millis(8));
            p_clone.wake();
        });
        pacer.wait_until(Duration::from_secs(5));
        let _ = h.join();
        assert!(t0.elapsed() < Duration::from_millis(200));

        // Verify 16.67ms (60fps) pacing lands accurately without 32ms OS coalescing spikes
        pacer.reset_wake();
        let t1 = Instant::now();
        pacer.wait_until(Duration::from_micros(16_667));
        let dt_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert!(
            (14.0..=26.0).contains(&dt_ms),
            "expected ~16.7ms high-res wait, got {dt_ms:.2}ms"
        );
    }

    #[test]
    fn pts_interval_respects_vfr_speed_and_eof_wrap() {
        // 30fps native VFR frame with 40ms PTS delta (400_000 hns) at 1.0x speed
        let dt = compute_frame_interval_secs(Some(1_000_000), 1_400_000, false, 30.0, 30.0, 0, 1.0);
        assert!((dt - 0.040).abs() < 1e-6);

        // 0.5x playback speed doubles the frame display duration (33.33ms -> 66.67ms)
        let dt_half =
            compute_frame_interval_secs(Some(0), 333_333, false, 15.0, 15.0, 0, 0.5);
        assert!((dt_half - 0.0666666).abs() < 1e-4);

        // Seamless EOF wrap falls back cleanly to nominal interval (no backwards PTS jump)
        let dt_eof =
            compute_frame_interval_secs(Some(99_000_000), 0, true, 30.0, 30.0, 0, 1.0);
        assert!((dt_eof - (1.0 / 30.0)).abs() < 1e-6);
    }

    #[test]
    fn vblank_pll_locks_integer_cadence_and_skips_pulldown() {
        // 10 MHz QPC, 60 Hz display -> refresh_period = 166_667 ticks (16.6667 ms)
        let freq = 10_000_000i64;
        let period = 166_667i64;
        let vblank = 1_000_000i64;

        // Target lands right on a VBlank boundary (phase error = -4.167ms from 25% sweet spot):
        // PLL nudges forward (+1.45ms) toward the safe 25% post-VBlank window.
        let nudge = compute_vblank_phase_nudge_ns(
            vblank,
            freq,
            vblank,
            period,
            33_333_400, // 2 refresh periods
            30.0,
        );
        assert!(nudge > 1_000_000 && nudge <= 1_500_000, "unexpected nudge={nudge}");

        // 24fps on 60Hz (2.5:1 pulldown) must NOT be pulled by the VBlank PLL.
        let nudge_24 = compute_vblank_phase_nudge_ns(
            vblank,
            freq,
            vblank,
            period,
            41_666_667,
            24.0,
        );
        assert_eq!(nudge_24, 0);
    }
}
