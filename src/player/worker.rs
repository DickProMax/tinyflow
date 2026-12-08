use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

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
    desired_state: PlaybackState,
    fps_cap: u32,
    dst_w: u32,
    dst_h: u32,
    stop: bool,
}

/// Manages a single monitor's zero-copy hardware video playback thread.
/// Completely sleeps on Condvar (0% CPU) when Paused, Hibernated, or NoVideo.
pub struct MonitorPlayer {
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
    telemetry: Arc<RwLock<WorkerTelemetry>>,
    handle: Option<JoinHandle<()>>,
}

impl MonitorPlayer {
    pub fn spawn(
        gpu: Arc<GpuContext>,
        hwnd: HWND,
        dst_w: u32,
        dst_h: u32,
        video_path: String,
        scale_mode: ScaleMode,
        initial_state: PlaybackState,
        fps_cap: u32,
    ) -> Self {
        let control = Arc::new((
            Mutex::new(WorkerControl {
                video_path: video_path.clone(),
                scale_mode,
                desired_state: initial_state,
                fps_cap,
                dst_w: dst_w.max(2),
                dst_h: dst_h.max(2),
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
        let tele_clone = Arc::clone(&telemetry);
        let hwnd_raw = hwnd.0 as isize;

        let handle = thread::Builder::new()
            .name("tinyflow-player".to_string())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                run_worker_loop(
                    gpu,
                    HWND(hwnd_raw as *mut _),
                    ctrl_clone,
                    tele_clone,
                );
                unsafe {
                    CoUninitialize();
                }
            })
            .ok();

        Self {
            control,
            telemetry,
            handle,
        }
    }

    pub fn update(
        &self,
        video_path: String,
        scale_mode: ScaleMode,
        desired_state: PlaybackState,
        fps_cap: u32,
        dst_w: u32,
        dst_h: u32,
    ) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            guard.video_path = video_path;
            guard.scale_mode = scale_mode;
            guard.desired_state = desired_state;
            guard.fps_cap = fps_cap;
            guard.dst_w = dst_w.max(2);
            guard.dst_h = dst_h.max(2);
            cvar.notify_all();
        }
    }

    pub fn set_state(&self, desired_state: PlaybackState, fps_cap: u32) {
        let (lock, cvar) = &*self.control;
        if let Ok(mut guard) = lock.lock() {
            if guard.desired_state != desired_state || guard.fps_cap != fps_cap {
                guard.desired_state = desired_state;
                guard.fps_cap = fps_cap;
                cvar.notify_all();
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
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run_worker_loop(
    gpu: Arc<GpuContext>,
    hwnd: HWND,
    control: Arc<(Mutex<WorkerControl>, Condvar)>,
    telemetry: Arc<RwLock<WorkerTelemetry>>,
) {
    let (init_w, init_h, init_scale) = {
        let g = control.0.lock().unwrap();
        (g.dst_w, g.dst_h, g.scale_mode)
    };

    let mut presenter = match DirectCompPresenter::new(&gpu, hwnd, init_w, init_h, init_scale) {
        Ok(p) => p,
        Err(e) => {
            if let Ok(mut t) = telemetry.write() {
                t.last_error = Some(format!("DirectComposition init failed: {e}"));
            }
            return;
        }
    };

    let mut decoder: Option<VideoDecoder> = None;
    let mut opened_path = String::new();
    let mut next_frame_due = Instant::now();
    let mut fps_window_start = Instant::now();
    let mut fps_frames = 0u32;
    let mut measured_fps = 0.0f32;
    let mut frame_skip_accum = 0.0f32;
    let mut failed_path = String::new();

    loop {
        // Read current desired state; block with zero CPU if inactive.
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
                        let had_resources = decoder.is_some()
                            || presenter.active_path() != RenderPath::Idle;
                        if had_resources {
                            decoder = None;
                            opened_path.clear();
                            presenter.release_surfaces(&gpu);
                            gpu.trim_vram();
                        }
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
                            // Avoid busy-spinning on an unreadable file until user picks another.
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
        presenter.resize(cfg.dst_w, cfg.dst_h);

        // Open or reopen decoder when video path changes or waking from Hibernated.
        if decoder.is_none() || opened_path != cfg.video_path {
            decoder = None;
            opened_path.clear();
            failed_path.clear();
            frame_skip_accum = 0.0;

            match VideoDecoder::open(&cfg.video_path, &gpu) {
                Ok(dec) => {
                    opened_path = cfg.video_path.clone();
                    decoder = Some(dec);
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

        // Compute target cadence (respecting FPS cap and battery throttle) while maintaining 1.0x speed.
        let native_fps = dec.native_fps.clamp(1.0, 240.0);
        let target_fps = if cfg.fps_cap > 0 {
            (cfg.fps_cap as f32).min(native_fps)
        } else {
            native_fps
        };

        // Wait until next frame deadline using Condvar::wait_timeout (never sets timeBeginPeriod(1)).
        let now = Instant::now();
        if next_frame_due > now {
            let wait_dur = next_frame_due - now;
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

        // If target_fps < native_fps (e.g. 60fps source capped to 30fps or 20fps on battery),
        // discard surplus frames cleanly so playback remains at natural 1.0x wall-clock speed.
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
                if let Err(e) = presenter.present(&gpu, &frame) {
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
                    fps_frames += 1;
                    let elapsed = fps_window_start.elapsed().as_secs_f32();
                    if elapsed >= 1.0 {
                        measured_fps = fps_frames as f32 / elapsed;
                        fps_frames = 0;
                        fps_window_start = Instant::now();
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
                        None,
                    );
                }
            }
            Ok(None) => {
                // Empty video stream
                failed_path = opened_path.clone();
                continue;
            }
            Err(_) => {
                // Attempt graceful recovery by reopening once on transient error
                decoder = None;
                thread::sleep(Duration::from_millis(200));
                continue;
            }
        }

        let frame_interval = Duration::from_secs_f64(1.0 / target_fps as f64);
        next_frame_due += frame_interval;
        // Clamp drift if we fell behind by > 2 frames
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
