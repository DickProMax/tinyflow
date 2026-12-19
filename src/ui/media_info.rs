use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::{OversizePrompt, WM_MEDIA_READY};
use crate::config::{ImportResolution, PlaybackMode};
use crate::player::transcode::{existing_copy_for_preset, format_copy_meta, VideoInfo};

// Keep a quick sweep through the gallery from queuing the entire library.
const MAX_PREVIEW_PROBES: usize = 3;

struct Request {
    path: String,
    id: u64,
    suggest: Option<(ImportResolution, PlaybackMode)>,
}

pub(super) struct Details {
    pub info: VideoInfo,
    pub label: String,
}

impl Details {
    fn new(info: VideoInfo) -> Self {
        let label = if info.size_bytes == 0 && info.width == 0 {
            "—".into()
        } else {
            format_copy_meta(info.width, info.height, info.size_bytes)
        };
        Self { info, label }
    }
}

struct Reply {
    request: Request,
    details: Details,
}

// The worker never touches the renderer. A completion repaints only the current
// viewport, whose visible rows get first choice of the newly available slots.
pub(super) struct MediaCache {
    requests: Sender<Request>,
    replies: Receiver<Reply>,
    next_id: u64,
    pending: HashMap<String, u64>,
    ready: HashMap<String, Details>,
}

impl MediaCache {
    pub fn new(hwnd: HWND) -> Self {
        let (requests, work) = mpsc::channel::<Request>();
        let (done, replies) = mpsc::channel();
        let hwnd_raw = hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("tinyflow-info".into()).spawn(move || {
            while let Ok(mut request) = work.recv() {
                let info = VideoInfo::read(&request.path);
                request.suggest = request.suggest.filter(|&(preset, mode)| {
                    info.suggests_copy(preset, mode)
                        && existing_copy_for_preset(Path::new(&request.path), preset).is_none()
                });
                if done.send(Reply { request, details: Details::new(info) }).is_err() {
                    break;
                }
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _), WM_MEDIA_READY, WPARAM(0), LPARAM(0),
                    );
                }
            }
        });
        Self::with_channels(requests, replies)
    }

    fn with_channels(requests: Sender<Request>, replies: Receiver<Reply>) -> Self {
        Self { requests, replies, next_id: 0, pending: HashMap::new(), ready: HashMap::new() }
    }

    fn enqueue(&mut self, path: &str, key: String, suggest: Option<(ImportResolution, PlaybackMode)>) {
        self.next_id = self.next_id.wrapping_add(1);
        let request = Request { path: path.to_owned(), id: self.next_id, suggest };
        if self.requests.send(request).is_ok() {
            self.pending.insert(key, self.next_id);
        } else {
            self.ready.insert(key, Details::new(VideoInfo::default()));
        }
    }

    pub fn request(&mut self, path: &str) -> Option<&Details> {
        let key = path.to_ascii_lowercase();
        if !self.ready.contains_key(&key) && !self.pending.contains_key(&key)
            && self.pending.len() < MAX_PREVIEW_PROBES
        {
            self.enqueue(path, key.clone(), None);
        }
        self.ready.get(&key)
    }

    pub fn check_import(&mut self, path: &str, preset: ImportResolution, mode: PlaybackMode) {
        self.invalidate(path);
        self.enqueue(path, path.to_ascii_lowercase(), Some((preset, mode)));
    }

    pub fn invalidate(&mut self, path: &str) {
        let key = path.to_ascii_lowercase();
        self.pending.remove(&key);
        self.ready.remove(&key);
    }

    pub fn collect(&mut self) -> Option<OversizePrompt> {
        let mut prompt = None;
        while let Ok(Reply { request, details }) = self.replies.try_recv() {
            let key = request.path.to_ascii_lowercase();
            // A replacement can finish before a previous probe of the same path returns.
            if self.pending.get(&key) != Some(&request.id) {
                continue;
            }
            self.pending.remove(&key);
            if let Some((preset, mode)) = request.suggest {
                prompt = Some(OversizePrompt { path: request.path, preset, mode, info: details.info });
            }
            self.ready.insert(key, details);
        }
        prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn visible_rows_share_a_bounded_queue_and_retry_deferred_requests() {
        let (tx, work) = mpsc::channel();
        let (done, rx) = mpsc::channel();
        let mut cache = MediaCache::with_channels(tx, rx);
        for i in 0..100 {
            cache.request(&format!("row{i}.mp4"));
            cache.request(&format!("ROW{i}.MP4"));
        }
        let mut requests: Vec<_> = work.try_iter().collect();
        assert_eq!(requests.len(), MAX_PREVIEW_PROBES);
        assert_eq!(requests[1].path, "row1.mp4");
        let request = requests.remove(0);
        done.send(Reply { request, details: Details::new(VideoInfo::default()) }).unwrap();
        cache.collect();
        assert_eq!(cache.request("Row0.mp4").unwrap().label, "—");
        cache.request("row99.mp4");
        assert_eq!(work.try_recv().unwrap().path, "row99.mp4");
    }

    #[test]
    fn replaced_media_and_changed_playback_cannot_receive_a_stale_suggestion() {
        let (tx, work) = mpsc::channel();
        let (done, rx) = mpsc::channel();
        let mut cache = MediaCache::with_channels(tx, rx);
        let mut config = AppConfig {
            video_path: "active.mp4".into(),
            playback_mode: PlaybackMode::Balanced,
            ..AppConfig::default()
        };
        let preset = config.suggested_resolution().unwrap();
        let submit = |request, width| {
            let details = Details::new(VideoInfo { width, height: 2160, size_bytes: 100 << 20 });
            done.send(Reply { request, details }).unwrap();
        };
        cache.check_import("active.mp4", preset, config.playback_mode);
        cache.check_import("ACTIVE.MP4", preset, config.playback_mode);
        submit(work.try_recv().unwrap(), 4096);
        assert!(cache.collect().is_none());
        assert!(cache.request("active.mp4").is_none());
        submit(work.try_recv().unwrap(), 3840);
        let prompt = cache.collect().unwrap();
        assert_eq!(prompt.info.width, 3840);
        assert!(prompt.applies_to(&config));
        config.video_path = "next.mp4".into();
        assert!(!prompt.applies_to(&config));
        config.video_path = "active.mp4".into();
        config.playback_mode = PlaybackMode::HighFidelity;
        assert!(!prompt.applies_to(&config));
    }
}
