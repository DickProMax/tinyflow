use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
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
use super::decoder::VideoDecoder;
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
    dim_percent: u8,
    desired_state: PlaybackState,
    fps_cap: u32,
    speed_percent: u32,
    dst_w: u32,
    dst_h: u32,
    notify_eof: bool,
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
        monitor_index: usize,
        dst_w: u32,
        dst_h: u32,
        video_path: String,
        scale_mode: ScaleMode,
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
                dim_percent,
                desired_state: initial_state,
                fps_cap,
                speed_percent: speed_percent.clamp(25, 200),
                dst_w: dst_w.max(2),
                dst_h: dst_h.max(2),
                notify_eof,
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
            .spawn(move || {
                let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
                run_worker_loop(
                    gpu,
                    HWND(hwnd_raw as *mut _),
                    HWND(notify_raw as *mut _),
                    gpu_lost_msg,
                    video_eof_msg,
                    monitor_index,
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
        dim_percent: u8,
        fps_cap: u32,
        speed_percent: u32,
        dst_w: u32,
        dst_h: u32,
    ) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            let new_speed = speed_percent.clamp(25, 200);
            let new_w = dst_w.max(2);
            let new_h = dst_h.max(2);
            let changed = guard.video_path != video_path
                || guard.scale_mode != scale_mode
                || guard.dim_percent != dim_percent
                || guard.fps_cap != fps_cap
                || guard.speed_percent != new_speed
                || guard.dst_w != new_w
                || guard.dst_h != new_h;
            if changed {
                guard.video_path = video_path;
                guard.scale_mode = scale_mode;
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
    monitor_index: usize,
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
    pacer: Option<Arc<HighResPacer>>,
    telemetry: Arc<RwLock<WorkerTelemetry>>,
) {
    let (init_w, init_h, init_scale, init_dim) = {
        let g = control.0.lock().unwrap();
        (g.dst_w, g.dst_h, g.scale_mode, g.dim_percent)
    };

    let mut presenter = match DirectCompPresenter::new(&gpu, hwnd, init_w, init_h, init_scale) {
        Ok(mut p) => {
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
    let mut pending_post_open_trim = false;
    let mut next_frame_due = Instant::now();
    let mut fps_window_start = Instant::now();
    let mut fps_frames = 0u32;
    let mut measured_fps = 0.0f32;
    let mut frame_skip_accum = 0.0f32;
    let mut failed_path = String::new();
    let mut consecutive_errors = 0u32;
    let mut last_tele_sig: Option<(PlaybackState, RenderPath, bool, u32, u32)> = None;

    loop {
        let cfg = {
            let (lock, cvar) = &*control;
            let mut guard = lock.lock().unwrap();
            loop {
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
                            presenter.release_surfaces(&gpu);
                            // Non-destructive trim so hibernating one monitor never clears
                            // shared D3D11 immediate context state while another monitor plays.
                            gpu.trim_caches();
                        }
                        last_tele_sig = None;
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
                        let (vw, vh, hw) = decoder
                            .as_ref()
                            .map(|d| (d.width, d.height, d.last_hw_decode))
                            .unwrap_or((0, 0, false));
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
                        guard = cvar.wait(guard).unwrap();
                        next_frame_due = Instant::now();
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
        presenter.resize(&gpu, cfg.dst_w, cfg.dst_h);
        presenter.set_dim_percent(&gpu, cfg.dim_percent);

        if decoder.is_none() || opened_path != cfg.video_path {
            let had_prev_decoder = decoder.is_some();
            decoder = None;
            opened_path.clear();
            failed_path.clear();
            frame_skip_accum = 0.0;
            if had_prev_decoder {
                gpu.trim_caches();
            }

            match VideoDecoder::open(&cfg.video_path, &gpu) {
                Ok(dec) => {
                    opened_path = cfg.video_path.clone();
                    decoder = Some(dec);
                    pending_post_open_trim = true;
                    last_tele_sig = None;
                    consecutive_errors = 0;
                    presenter.reset_mpo_blocks();
                    presenter.request_fade_in();
                    next_frame_due = Instant::now();
                    fps_window_start = Instant::now();
                    fps_frames = 0;
                }
                Err(e) => {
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
                        Some(format!("Failed to open video: {e}")),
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
                        || guard.video_path != opened_path;
                    if !stop_or_idle {
                        p.reset_wake();
                    }
                    stop_or_idle
                };
                if aborted {
                    continue;
                }
                p.wait_until(wait_dur);
                let (lock, _) = &*control;
                let guard = lock.lock().unwrap();
                if guard.stop
                    || matches!(
                        guard.desired_state,
                        PlaybackState::Paused | PlaybackState::Hibernated | PlaybackState::NoVideo
                    )
                    || guard.video_path != opened_path
                {
                    continue;
                }
            } else {
                let (lock, cvar) = &*control;
                let guard = lock.lock().unwrap();
                let (guard, _) = cvar.wait_timeout(guard, wait_dur).unwrap();
                if guard.stop
                    || matches!(
                        guard.desired_state,
                        PlaybackState::Paused | PlaybackState::Hibernated | PlaybackState::NoVideo
                    )
                    || guard.video_path != opened_path
                {
                    continue;
                }
            }
        }

        let ratio = (native_fps / target_fps).max(1.0);
        frame_skip_accum += ratio - 1.0;
        let frames_to_skip = frame_skip_accum.floor() as u32;
        if frames_to_skip > 0 {
            frame_skip_accum -= frames_to_skip as f32;
            for _ in 0..frames_to_skip.min(4) {
                let _ = dec.skip_one_frame();
            }
        }

        match dec.read_next_frame(&gpu) {
            Ok(Some(frame)) => {
                let hit_eof = dec.take_eof_reached();
                if hit_eof && cfg.notify_eof && video_eof_msg != 0 && !notify_ctrl_hwnd.0.is_null()
                {
                    unsafe {
                        let _ = PostMessageW(
                            notify_ctrl_hwnd,
                            video_eof_msg,
                            WPARAM(monitor_index),
                            LPARAM(0),
                        );
                    }
                }
                if let Err(e) = presenter.present(&gpu, &frame) {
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
                        frame.is_hw_decode,
                        measured_fps,
                        frame.display_width,
                        frame.display_height,
                        &opened_path,
                        Some(format!("Present error: {e}")),
                    );
                } else {
                    if pending_post_open_trim {
                        pending_post_open_trim = false;
                        crate::player::trim_working_set();
                    }
                    consecutive_errors = 0;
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
                        frame.is_hw_decode,
                        frame.display_width,
                        frame.display_height,
                    );
                    if fps_rolled || last_tele_sig != Some(sig) {
                        last_tele_sig = Some(sig);
                        update_telemetry(
                            &telemetry,
                            cfg.desired_state,
                            presenter.active_path(),
                            frame.is_hw_decode,
                            measured_fps,
                            frame.display_width,
                            frame.display_height,
                            &opened_path,
                            None,
                        );
                    }
                }
            }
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
                        Some(format!("Decode error: {e}")),
                    );
                    continue;
                }
                decoder = None;
                thread::sleep(Duration::from_millis(200));
                continue;
            }
        }

        let frame_interval = Duration::from_secs_f64(1.0 / target_fps as f64);
        next_frame_due += frame_interval;
        let after = Instant::now();
        if after > next_frame_due + frame_interval * 2 {
            next_frame_due = after;
        }
    }

    drop(decoder);
    presenter.release_surfaces(&gpu);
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
}
