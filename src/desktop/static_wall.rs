use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice,
    D3D11_BIND_RENDER_TARGET, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, MFCreateAttributes, MFCreateMediaType,
    MFCreateSourceReaderFromURL, MFMediaType_Video, MFShutdown, MFStartup, MFVideoArea,
    MFVideoFormat_RGB32, MFSTARTUP_LITE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION, DWPOS_FILL, DWPOS_FIT,
    DWPOS_STRETCH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SPI_SETDESKWALLPAPER,
};

use crate::config::{AppConfig, ScaleMode};
use crate::player::decoder::{DecodedFrame, VideoColorSpace, VideoDecoder};
use crate::player::gpu::GpuContext;

const MAX_FRAME_CACHE_FILES: usize = 12;
const MAX_FRAME_CACHE_BYTES: u64 = 80 * 1024 * 1024;

/// Finds the `IDesktopWallpaper` monitor device path string matching the primary display rect
/// so multi-monitor systems only update the primary monitor's static wallpaper (preserving
/// secondary monitors' user wallpapers). Returns `None` on single-monitor systems or fallback.
unsafe fn find_primary_monitor_wallpaper_id(dw: &IDesktopWallpaper) -> Option<String> {
    let count = dw.GetMonitorDevicePathCount().ok()?;
    if count <= 1 {
        return None;
    }
    let primary = crate::desktop::primary_monitor()?;
    for i in 0..count {
        let Ok(pw) = dw.GetMonitorDevicePathAt(i) else {
            continue;
        };
        let id = pwstr_to_string_and_free(pw);
        if id.is_empty() {
            continue;
        }
        let id_h = HSTRING::from(&id);
        if let Ok(rc) = dw.GetMonitorRECT(&id_h) {
            if rc.left == primary.rect.left
                && rc.top == primary.rect.top
                && rc.right == primary.rect.right
                && rc.bottom == primary.rect.bottom
            {
                return Some(id);
            }
        }
    }
    None
}

/// Reads the user's current Windows static desktop wallpaper and position so TinyFlow can
/// cleanly restore it if the user disables static sync or uninstalls the app.
pub fn capture_original_wallpaper() -> Option<(String, i32)> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| {
            let dw: IDesktopWallpaper =
                CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()?;
            let primary_id = find_primary_monitor_wallpaper_id(&dw);
            let pw: PWSTR = if let Some(ref id) = primary_id {
                let id_h = HSTRING::from(id);
                dw.GetWallpaper(&id_h)
                    .or_else(|_| dw.GetWallpaper(PCWSTR::null()))
                    .ok()?
            } else {
                dw.GetWallpaper(PCWSTR::null()).ok()?
            };
            let path = pwstr_to_string_and_free(pw);
            let pos = dw.GetPosition().map(|p| p.0).unwrap_or(DWPOS_FILL.0);
            if path.is_empty() || is_tinyflow_fallback_path(&path) {
                None
            } else {
                Some((path, pos))
            }
        })();
        if com_ok {
            CoUninitialize();
        }
        result
    }
}

/// Restores the user's previously backed-up Windows static desktop wallpaper & position.
pub fn restore_original_wallpaper(original_path: &str, original_pos: i32) {
    let generation = SYNC_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    if original_path.is_empty()
        || is_tinyflow_fallback_path(original_path)
        || !Path::new(original_path).exists()
    {
        return;
    }
    let path_owned = original_path.to_string();
    thread::Builder::new()
        .name("tinyflow-static-restore".to_string())
        .spawn(move || {
            let Ok(_guard) = SYNC_LOCK.lock() else {
                return;
            };
            if generation == SYNC_GEN.load(Ordering::Acquire) {
                restore_original_wallpaper_blocking(&path_owned, original_pos);
            }
        })
        .ok();
}

pub fn restore_original_wallpaper_blocking(original_path: &str, original_pos: i32) {
    if original_path.is_empty()
        || is_tinyflow_fallback_path(original_path)
        || !Path::new(original_path).exists()
    {
        return;
    }
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let h_path = HSTRING::from(original_path);
        let applied = if let Ok(dw) =
            CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL)
        {
            if original_pos >= 0 {
                let _ = dw.SetPosition(DESKTOP_WALLPAPER_POSITION(original_pos));
            }
            if let Some(primary_id) = find_primary_monitor_wallpaper_id(&dw) {
                let id_h = HSTRING::from(&primary_id);
                dw.SetWallpaper(&id_h, &h_path)
                    .or_else(|_| dw.SetWallpaper(PCWSTR::null(), &h_path))
                    .is_ok()
            } else {
                dw.SetWallpaper(PCWSTR::null(), &h_path).is_ok()
            }
        } else {
            false
        };

        if !applied {
            let wide: Vec<u16> = original_path
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let _ = SystemParametersInfoW(
                SPI_SETDESKWALLPAPER,
                0,
                Some(wide.as_ptr() as *mut _),
                SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
            );
        }
        if com_ok {
            CoUninitialize();
        }
    }
}

static SYNC_GEN: AtomicU64 = AtomicU64::new(0);
static SYNC_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn cancel_pending_sync() {
    SYNC_GEN.fetch_add(1, Ordering::AcqRel);
}

// A single independent texture keeps the decoder's entire surface array out
// of the queue. A frame borrowed for the legacy path stays on its own thread.
struct StaticFrame {
    texture: ID3D11Texture2D,
    texture_desc: D3D11_TEXTURE2D_DESC,
    subresource_index: u32,
    display_offset_x: u32,
    display_offset_y: u32,
    display_width: u32,
    display_height: u32,
    par_num: u32,
    par_den: u32,
    color_space: VideoColorSpace,
}

impl StaticFrame {
    fn from_frame(frame: &DecodedFrame) -> Self {
        Self {
            texture: frame.texture.clone(),
            texture_desc: frame.texture_desc,
            subresource_index: frame.subresource_index,
            display_offset_x: frame.display_offset_x,
            display_offset_y: frame.display_offset_y,
            display_width: frame.display_width,
            display_height: frame.display_height,
            par_num: frame.par_num,
            par_den: frame.par_den,
            color_space: frame.color_space,
        }
    }

    fn snapshot(gpu: &GpuContext, frame: &DecodedFrame) -> Option<Self> {
        // CopySubresourceRegion cannot report an invalid source slice.
        if frame.texture_desc.MipLevels != 1
            || frame.texture_desc.SampleDesc.Count != 1
            || frame.subresource_index >= frame.texture_desc.ArraySize
        {
            return None;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            ArraySize: 1,
            MipLevels: 1,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            MiscFlags: 0,
            CPUAccessFlags: 0,
            ..frame.texture_desc
        };
        let mut texture = None;
        unsafe {
            gpu.device.CreateTexture2D(&desc, None, Some(&mut texture)).ok()?;
            let texture = texture?;
            gpu.context.CopySubresourceRegion(
                &texture, 0, 0, 0, 0, &frame.texture, frame.subresource_index, None,
            );
            Some(Self {
                texture,
                texture_desc: desc,
                subresource_index: 0,
                ..Self::from_frame(frame)
            })
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FirstFrameRequest {
    generation: u64,
    requested: Arc<AtomicBool>,
    sender: mpsc::SyncSender<StaticFrame>,
}

impl FirstFrameRequest {
    pub(crate) fn capture(self, gpu: &GpuContext, frame: &DecodedFrame) {
        if self.requested.swap(false, Ordering::AcqRel)
            && self.generation == SYNC_GEN.load(Ordering::Acquire)
        {
            if let Some(snapshot) = StaticFrame::snapshot(gpu, frame) {
                let _ = self.sender.try_send(snapshot);
            }
        }
    }
}

struct StaticSync {
    generation: u64,
    requested: Arc<AtomicBool>,
    receiver: Option<mpsc::Receiver<StaticFrame>>,
}

impl StaticSync {
    fn channel(generation: u64) -> (Self, FirstFrameRequest) {
        let requested = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(1);
        let sync = Self {
            generation,
            requested: Arc::clone(&requested),
            receiver: Some(receiver),
        };
        (sync, FirstFrameRequest { generation, requested, sender })
    }

    fn current(&self) -> bool {
        self.generation == SYNC_GEN.load(Ordering::Acquire)
    }

    fn wait_for_frame(&mut self) -> Option<StaticFrame> {
        // Only the background exporter waits. A paused, already playing or
        // unavailable player drops the sender and goes straight to fallback.
        // Disconnect on timeout so late copies cannot queue behind a fallback.
        let receiver = self.receiver.take()?;
        self.requested.store(true, Ordering::Release);
        let frame = receiver.recv_timeout(Duration::from_millis(250)).ok();
        self.requested.store(false, Ordering::Release);
        frame
    }
}

/// Asynchronously extracts frame 0 of `video_path` into a content-addressed, dim-premultiplied
/// 24-bit BMP cache (using D3D11VA hardware decode + VideoProcessor HDR10->SDR tone-mapping when
/// available, with Media Foundation CPU fallback) and applies it to the primary monitor's Windows
/// static desktop wallpaper so Hibernate / Deep Sleep / wake / exit never flashes.
/// Serialized with a generation counter so rapid wallpaper switching skips stale jobs cleanly.
pub(crate) fn sync_first_frame_async(
    video_path: String,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    gpu: Option<Arc<GpuContext>>,
) -> Option<FirstFrameRequest> {
    if video_path.is_empty() {
        return None;
    }
    let generation = SYNC_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let (mut sync, request) = StaticSync::channel(generation);
    let gpu = gpu.as_ref().filter(|g| g.has_video_support).map(Arc::downgrade);
    let clamped_offset_x = cover_offset_x.min(100);
    let clamped_offset_y = cover_offset_y.min(100);
    let clamped_dim = dim_percent.min(60);
    thread::Builder::new()
        .name("tinyflow-static-sync".to_string())
        .stack_size(256 * 1024)
        .spawn(move || {
            if !sync.current() {
                return;
            };
            let _ = sync_first_frame_blocking(
                &video_path,
                scale_mode,
                clamped_offset_x,
                clamped_offset_y,
                clamped_dim,
                gpu,
                &mut sync,
            );
        })
        .ok()?;
    Some(request)
}

fn sync_first_frame_blocking(
    video_path: &str,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    gpu: Option<Weak<GpuContext>>,
    sync: &mut StaticSync,
) -> Result<(), String> {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let res = extract_and_apply(
            video_path,
            scale_mode,
            cover_offset_x,
            cover_offset_y,
            dim_percent,
            gpu,
            sync,
        );
        if com_ok {
            CoUninitialize();
        }
        res
    }
}

fn frame_cached(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.len() > 54)
}

fn frame_cache_dir() -> PathBuf {
    AppConfig::config_dir().join("frames")
}

#[allow(clippy::too_many_arguments)]
fn compute_frame_cache_key(
    video_path: &str,
    file_len: u64,
    mtime_secs: u64,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    mon_dims: Option<(u32, u32)>,
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    mix(&mut h, b"tf_frame_v2|");
    mix(&mut h, video_path.to_ascii_lowercase().as_bytes());
    mix(&mut h, &file_len.to_le_bytes());
    mix(&mut h, &mtime_secs.to_le_bytes());
    mix(&mut h, scale_mode.as_str().as_bytes());
    mix(
        &mut h,
        &[
            cover_offset_x.min(100),
            cover_offset_y.min(100),
            dim_percent.min(60),
        ],
    );
    let (mw, mh) = mon_dims.unwrap_or((0, 0));
    mix(&mut h, &mw.to_le_bytes());
    mix(&mut h, &mh.to_le_bytes());
    h
}

fn file_meta_signature(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let secs = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some((m.len(), secs))
}

/// Evicts oldest cached BMP frames beyond `max_files` or `max_bytes`, always keeping `keep_path`.
fn prune_frame_cache(dir: &Path, keep_path: &Path, max_files: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with("frame_") || !name.ends_with(".bmp") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            items.push((p, meta.len(), mtime));
        }
    }
    // Sort newest first
    items.sort_by_key(|item| std::cmp::Reverse(item.2));
    let mut kept_files = 0usize;
    let mut kept_bytes = 0u64;
    for (p, len, _) in items {
        let is_keep = p == keep_path;
        if is_keep || (kept_files < max_files && kept_bytes.saturating_add(len) <= max_bytes) {
            kept_files += 1;
            kept_bytes = kept_bytes.saturating_add(len);
        } else {
            let _ = std::fs::remove_file(&p);
        }
    }
}

unsafe fn apply_wallpaper_bmp(
    dw: Option<&IDesktopWallpaper>,
    bmp_path: &Path,
    pos: DESKTOP_WALLPAPER_POSITION,
) {
    let bmp_h = HSTRING::from(bmp_path.as_os_str());
    let applied = if let Some(dw) = dw {
        let _ = dw.SetPosition(pos);
        if let Some(primary_id) = find_primary_monitor_wallpaper_id(dw) {
            let id_h = HSTRING::from(&primary_id);
            dw.SetWallpaper(&id_h, &bmp_h)
                .or_else(|_| dw.SetWallpaper(PCWSTR::null(), &bmp_h))
                .is_ok()
        } else {
            dw.SetWallpaper(PCWSTR::null(), &bmp_h).is_ok()
        }
    } else {
        false
    };

    if !applied {
        let wide: Vec<u16> = bmp_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_ptr() as *mut _),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        );
    }
}

unsafe fn extract_and_apply(
    video_path: &str,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    gpu: Option<Weak<GpuContext>>,
    sync: &mut StaticSync,
) -> Result<(), String> {
    let Some((file_len, mtime_secs)) = file_meta_signature(Path::new(video_path)) else {
        return Ok(());
    };
    let pos = match scale_mode {
        ScaleMode::Cover => DWPOS_FILL,
        ScaleMode::Contain => DWPOS_FIT,
        ScaleMode::Stretch => DWPOS_STRETCH,
    };

    let mon_dims = crate::desktop::primary_monitor()
        .map(|m| (m.width().max(2) as u32, m.height().max(2) as u32));
    let cache_key = compute_frame_cache_key(
        video_path,
        file_len,
        mtime_secs,
        scale_mode,
        cover_offset_x,
        cover_offset_y,
        dim_percent,
        mon_dims,
    );
    let cache_dir = frame_cache_dir();
    let bmp_path = cache_dir.join(format!("frame_{cache_key:016x}.bmp"));

    // The player offers frame zero only once. Request it while an older export
    // may still be finishing, before serializing GPU readback and Explorer calls.
    let snapshot = if gpu.is_some() && !frame_cached(&bmp_path) && sync.current() {
        sync.wait_for_frame()
    } else {
        None
    };
    let Ok(_guard) = SYNC_LOCK.lock() else {
        return Ok(());
    };
    if !sync.current() {
        return Ok(());
    }
    // The previous exporter may have populated or pruned the cache in the meantime.
    let cached = frame_cached(&bmp_path);
    if cached {
        drop(snapshot);
    } else {
        let device = gpu.and_then(|weak| weak.upgrade());
        let gpu = device.as_deref();
        let reused = gpu.is_some_and(|g| {
            snapshot.is_some_and(|frame| {
                export_gpu_frame(
                    g, &frame, &bmp_path, scale_mode, cover_offset_x, cover_offset_y,
                    dim_percent, mon_dims,
                ).is_ok()
            })
        });

        if !reused && sync.current() {
            // A missing frame, unsupported texture or late worker still has
            // the independent hardware path and ultimately the CPU reader.
            MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| e.to_string())?;
            let result = if gpu.is_some_and(|g| {
                extract_first_frame_bmp_gpu(
                    g, video_path, &bmp_path, scale_mode, cover_offset_x, cover_offset_y,
                    dim_percent, mon_dims,
                ).is_ok()
            }) {
                Ok(())
            } else {
                extract_first_frame_bmp_cpu(
                    video_path, &bmp_path, scale_mode, cover_offset_x, cover_offset_y,
                    dim_percent, mon_dims,
                )
            };
            let _ = MFShutdown();
            crate::player::trim_working_set();
            result?;
        }
    }

    if !sync.current() {
        return Ok(());
    }
    let dw = CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL).ok();
    if sync.current() {
        apply_wallpaper_bmp(dw.as_ref(), &bmp_path, pos);
        if !cached {
            prune_frame_cache(&cache_dir, &bmp_path, MAX_FRAME_CACHE_FILES, MAX_FRAME_CACHE_BYTES);
        }
    }
    Ok(())
}

fn decode_first_gpu_frame(
    gpu: &GpuContext,
    video_path: &str,
) -> Result<(VideoDecoder, DecodedFrame), String> {
    let mut decoder = VideoDecoder::open(video_path, gpu).map_err(|e| e.to_string())?;
    let frame = decoder
        .read_next_frame(gpu)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "no GPU frame decoded".to_string())?;
    Ok((decoder, frame))
}

/// Hardware-accelerated Frame-0 extractor: decodes via `VideoDecoder` (D3D11VA) and converts
/// NV12/P010 -> cropped SDR BT.709 BGRA via `ID3D11VideoProcessorBlt` (automatic HDR10->SDR tone
/// mapping) into a short-lived staging texture, releasing all GPU allocations before returning.
#[allow(clippy::too_many_arguments)]
unsafe fn extract_first_frame_bmp_gpu(
    gpu: &GpuContext,
    video_path: &str,
    bmp_path: &Path,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    mon_dims: Option<(u32, u32)>,
) -> Result<(), String> {
    let export = |input: &StaticFrame| {
        export_gpu_frame(
            gpu, input, bmp_path, scale_mode, cover_offset_x, cover_offset_y, dim_percent, mon_dims,
        )
    };
    let (decoder, frame) = decode_first_gpu_frame(gpu, video_path)?;
    if frame.texture_desc.ArraySize > 1 {
        if let Some(snapshot) = StaticFrame::snapshot(gpu, &frame) {
            // Submit the copy and release the decoder pool before allocating
            // the full-size BGRA render target and readback texture.
            drop(frame);
            drop(decoder);
            gpu.context.Flush();
            let result = export(&snapshot);
            if !matches!(result, Err(FrameExportError::RejectedInput(_))) || gpu.is_device_lost() {
                return result.map_err(String::from);
            }
            // Some drivers accept the copy but require a decoder-bound
            // texture for video processing. Retry directly once.
            drop(snapshot);
            let (_decoder, frame) = decode_first_gpu_frame(gpu, video_path)?;
            return export(&StaticFrame::from_frame(&frame)).map_err(String::from);
        }
    }
    export(&StaticFrame::from_frame(&frame)).map_err(String::from)
}

#[derive(Debug)]
enum FrameExportError {
    RejectedInput(String),
    Other(String),
}

impl From<String> for FrameExportError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

impl From<FrameExportError> for String {
    fn from(error: FrameExportError) -> Self {
        match error {
            FrameExportError::RejectedInput(message) | FrameExportError::Other(message) => message,
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn export_gpu_frame(
    gpu: &GpuContext,
    frame: &StaticFrame,
    bmp_path: &Path,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    mon_dims: Option<(u32, u32)>,
) -> Result<(), FrameExportError> {
    let (rt_tex, desc) = render_gpu_frame(
        gpu, frame, scale_mode, cover_offset_x, cover_offset_y, mon_dims,
    )?;
    // A 4K BGRA readback now needs 3.75 MiB instead of another 31.6 MiB.
    write_gpu_bmp(gpu, &rt_tex, desc, bmp_path, dim_percent, 256)
}

unsafe fn render_gpu_frame(
    gpu: &GpuContext,
    frame: &StaticFrame,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    mon_dims: Option<(u32, u32)>,
) -> Result<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC), FrameExportError> {
    let src_desc = frame.texture_desc;
    let par = if frame.par_num > 0 && frame.par_den > 0 {
        frame.par_num as f64 / frame.par_den as f64
    } else {
        1.0
    };
    let (crop_x, crop_y, out_w, out_h) = compute_static_crop_rect(
        src_desc.Width.max(2),
        src_desc.Height.max(2),
        frame.display_offset_x,
        frame.display_offset_y,
        frame.display_width.max(2),
        frame.display_height.max(2),
        par,
        mon_dims,
        scale_mode,
        cover_offset_x,
        cover_offset_y,
    );

    let video_device: ID3D11VideoDevice = gpu.device.cast().map_err(|e| e.to_string())?;
    let video_context: ID3D11VideoContext = gpu.context.cast().map_err(|e| e.to_string())?;
    let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
        InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
        InputWidth: src_desc.Width,
        InputHeight: src_desc.Height,
        OutputWidth: out_w,
        OutputHeight: out_h,
        Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        ..Default::default()
    };
    let enumerator = video_device
        .CreateVideoProcessorEnumerator(&content_desc)
        .map_err(|e| e.to_string())?;
    let processor = video_device
        .CreateVideoProcessor(&enumerator, 0)
        .map_err(|e| e.to_string())?;

    if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
        vc1.VideoProcessorSetStreamColorSpace1(&processor, 0, frame.color_space.to_dxgi_ycbcr());
        vc1.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
    }

    let rt_desc = D3D11_TEXTURE2D_DESC {
        Width: out_w,
        Height: out_h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut rt_tex: Option<ID3D11Texture2D> = None;
    gpu.device
        .CreateTexture2D(&rt_desc, None, Some(&mut rt_tex))
        .map_err(|e| e.to_string())?;
    let rt_tex = rt_tex.ok_or_else(|| "CreateTexture2D rt failed".to_string())?;

    let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
        },
    };
    let mut out_view = None;
    video_device
        .CreateVideoProcessorOutputView(&rt_tex, &enumerator, &out_view_desc, Some(&mut out_view))
        .map_err(|e| e.to_string())?;
    let out_view = out_view.ok_or_else(|| "CreateVideoProcessorOutputView failed".to_string())?;

    let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
        FourCC: 0,
        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPIV {
                MipSlice: 0,
                ArraySlice: frame.subresource_index,
            },
        },
    };
    let mut in_view = None;
    video_device
        .CreateVideoProcessorInputView(
            &frame.texture,
            &enumerator,
            &in_view_desc,
            Some(&mut in_view),
        )
        .map_err(|e| FrameExportError::RejectedInput(e.to_string()))?;
    let in_view = in_view.ok_or_else(|| {
        FrameExportError::RejectedInput("CreateVideoProcessorInputView failed".to_string())
    })?;

    let src_rect = RECT {
        left: crop_x as i32,
        top: crop_y as i32,
        right: (crop_x + out_w) as i32,
        bottom: (crop_y + out_h) as i32,
    };
    let dst_rect = RECT {
        left: 0,
        top: 0,
        right: out_w as i32,
        bottom: out_h as i32,
    };
    video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
    video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
    video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));

    let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
        Enable: true.into(),
        OutputIndex: 0,
        InputFrameOrField: 0,
        PastFrames: 0,
        FutureFrames: 0,
        ppPastSurfaces: std::ptr::null_mut(),
        pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
        ppFutureSurfaces: std::ptr::null_mut(),
        ppPastSurfacesRight: std::ptr::null_mut(),
        pInputSurfaceRight: std::mem::ManuallyDrop::new(None),
        ppFutureSurfacesRight: std::ptr::null_mut(),
    }];
    let blt_res = video_context.VideoProcessorBlt(&processor, &out_view, 0, &streams);
    std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
    blt_res.map_err(|e| FrameExportError::RejectedInput(e.to_string()))?;
    Ok((rt_tex, rt_desc))
}

unsafe fn write_gpu_bmp(
    gpu: &GpuContext,
    rt_tex: &ID3D11Texture2D,
    rt_desc: D3D11_TEXTURE2D_DESC,
    bmp_path: &Path,
    dim_percent: u8,
    strip_height: u32,
) -> Result<(), FrameExportError> {
    let mut stage_desc = rt_desc;
    stage_desc.Height = rt_desc.Height.min(strip_height.max(1));
    stage_desc.Usage = D3D11_USAGE_STAGING;
    stage_desc.BindFlags = 0;
    stage_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    let mut stage_tex: Option<ID3D11Texture2D> = None;
    gpu.device
        .CreateTexture2D(&stage_desc, None, Some(&mut stage_tex))
        .map_err(|e| e.to_string())?;
    let stage_tex = stage_tex.ok_or_else(|| "CreateTexture2D staging failed".to_string())?;

    if let Some(parent) = bmp_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let width = rt_desc.Width;
    let height = rt_desc.Height;
    write_bmp(bmp_path, width, height, |writer, row| {
        // BMP stores rows bottom-up. Reuse one staging texture and only read
        // the copied rows in the final, potentially shorter, top strip.
        let mut bottom = height;
        while bottom > 0 {
            let top = bottom.saturating_sub(stage_desc.Height);
            if stage_desc.Height == height {
                gpu.context.CopyResource(&stage_tex, rt_tex);
            } else {
                let region = D3D11_BOX {
                    left: 0,
                    top,
                    front: 0,
                    right: width,
                    bottom,
                    back: 1,
                };
                gpu.context.CopySubresourceRegion(
                    &stage_tex, 0, 0, 0, 0, rt_tex, 0, Some(&region),
                );
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context
                .Map(&stage_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(std::io::Error::other)?;
            let result = if !mapped.pData.is_null() && mapped.RowPitch >= width * 4 {
                write_bgra_rows(
                    writer, row, width, bottom - top, mapped.pData.cast(), mapped.RowPitch as i32,
                    dim_percent,
                )
            } else {
                Err(std::io::Error::other("mapped staging surface invalid"))
            };
            gpu.context.Unmap(&stage_tex, 0);
            result?;
            bottom = top;
        }
        Ok(())
    })
    .map_err(|e| FrameExportError::Other(e.to_string()))
}

#[allow(clippy::too_many_arguments)]
unsafe fn extract_first_frame_bmp_cpu(
    video_path: &str,
    bmp_path: &Path,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
    dim_percent: u8,
    mon_dims: Option<(u32, u32)>,
) -> Result<(), String> {
    let mut attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut attrs, 2).map_err(|e| e.to_string())?;
    let attrs = attrs.unwrap();
    attrs
        .SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)
        .map_err(|e| e.to_string())?;

    let url = HSTRING::from(video_path);
    let reader = MFCreateSourceReaderFromURL(&url, &attrs).map_err(|e| e.to_string())?;
    let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
    reader
        .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
        .map_err(|e| e.to_string())?;

    let out_type: IMFMediaType = MFCreateMediaType().map_err(|e| e.to_string())?;
    out_type
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| e.to_string())?;
    out_type
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)
        .map_err(|e| e.to_string())?;
    reader
        .SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out_type)
        .map_err(|e| e.to_string())?;

    let mut sample: Option<IMFSample> = None;
    for _ in 0..8 {
        let mut flags = 0u32;
        let mut ts = 0i64;
        reader
            .ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            )
            .map_err(|e| e.to_string())?;
        if sample.is_some() {
            break;
        }
    }
    let Some(sample) = sample else {
        return Err("no frame decoded".to_string());
    };

    let cur_mt = reader
        .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
        .map_err(|e| e.to_string())?;
    let native_mt = reader
        .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
        .ok();
    let packed = cur_mt
        .GetUINT64(&MF_MT_FRAME_SIZE)
        .unwrap_or((1920u64 << 32) | 1080);
    let width = ((packed >> 32) as u32).max(2);
    let height = ((packed & 0xFFFF_FFFF) as u32).max(2);

    // Match `VideoDecoder` + `DirectCompPresenter` 1:1 by reading `MF_MT_MINIMUM_DISPLAY_APERTURE`
    // (stripping H.264 16px macroblock padding such as 1088 -> 1080!) and pixel aspect ratio (PAR).
    let (ap_x, ap_y, ap_w, ap_h) = read_display_aperture(&cur_mt)
        .or_else(|| native_mt.as_ref().and_then(|mt| read_display_aperture(mt)))
        .unwrap_or((0, 0, width, height));
    let ap_x = ap_x.min(width.saturating_sub(2));
    let ap_y = ap_y.min(height.saturating_sub(2));
    let ap_w = ap_w.min(width.saturating_sub(ap_x)).max(2);
    let ap_h = ap_h.min(height.saturating_sub(ap_y)).max(2);

    let par = read_par(&cur_mt)
        .or_else(|| native_mt.as_ref().and_then(|mt| read_par(mt)))
        .unwrap_or(1.0);

    let (crop_x, crop_y, out_w, out_h) = compute_static_crop_rect(
        width,
        height,
        ap_x,
        ap_y,
        ap_w,
        ap_h,
        par,
        mon_dims,
        scale_mode,
        cover_offset_x,
        cover_offset_y,
    );

    let buffer = sample
        .ConvertToContiguousBuffer()
        .map_err(|e| e.to_string())?;
    if let Some(parent) = bmp_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let mut written = None;
    if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
        let mut scan0 = std::ptr::null_mut();
        let mut pitch = 0i32;
        if buf2d.Lock2D(&mut scan0, &mut pitch).is_ok() {
            if !scan0.is_null() && pitch != 0 {
                written = Some(write_bgra_bmp_region(
                    bmp_path,
                    out_w,
                    out_h,
                    scan0,
                    pitch,
                    crop_x,
                    crop_y,
                    dim_percent,
                ));
            }
            let _ = buf2d.Unlock2D();
        }
    }
    if written.is_none() {
        let mut ptr = std::ptr::null_mut();
        let mut cur_len = 0u32;
        if buffer.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
            let stride = (width * 4) as i32;
            if !ptr.is_null() && cur_len >= width * height * 4 {
                written = Some(write_bgra_bmp_region(
                    bmp_path,
                    out_w,
                    out_h,
                    ptr,
                    stride,
                    crop_x,
                    crop_y,
                    dim_percent,
                ));
            }
            let _ = buffer.Unlock();
        }
    }
    written
        .ok_or_else(|| "failed to read RGB32 buffer".to_string())?
        .map_err(|e| e.to_string())
}

/// Removes TinyFlow's temporary `static_fallback*.bmp` and cached `frames/*.bmp` files (used during uninstall).
pub fn cleanup_fallback_bmps() {
    let dir = AppConfig::config_dir();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("static_fallback") && name.ends_with(".bmp") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let frames_dir = frame_cache_dir();
    if frames_dir.exists() {
        let _ = std::fs::remove_dir_all(&frames_dir);
    }
}

fn is_tinyflow_fallback_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase().replace('/', "\\");
    (lower.contains("\\tinyflow\\static_fallback") && lower.ends_with(".bmp"))
        || (lower.contains("\\tinyflow\\frames\\frame_") && lower.ends_with(".bmp"))
}

unsafe fn pwstr_to_string_and_free(pw: PWSTR) -> String {
    if pw.0.is_null() {
        return String::new();
    }
    let s = pw.to_string().unwrap_or_default();
    CoTaskMemFree(Some(pw.0 as *const _));
    s
}

unsafe fn read_display_aperture(mt: &IMFMediaType) -> Option<(u32, u32, u32, u32)> {
    let mut area_bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
    let mut blob_size = 0u32;
    if mt
        .GetBlob(
            &MF_MT_MINIMUM_DISPLAY_APERTURE,
            &mut area_bytes,
            Some(&mut blob_size),
        )
        .is_ok()
        && blob_size as usize == std::mem::size_of::<MFVideoArea>()
    {
        let area: MFVideoArea = std::ptr::read_unaligned(area_bytes.as_ptr() as *const _);
        if area.Area.cx >= 2 && area.Area.cy >= 2 {
            return Some((
                area.OffsetX.value.max(0) as u32,
                area.OffsetY.value.max(0) as u32,
                area.Area.cx as u32,
                area.Area.cy as u32,
            ));
        }
    }
    None
}

unsafe fn read_par(mt: &IMFMediaType) -> Option<f64> {
    let packed = mt.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok()?;
    let num = (packed >> 32) as u32;
    let den = (packed & 0xFFFF_FFFF) as u32;
    if num > 0 && den > 0 {
        Some(num as f64 / den as f64)
    } else {
        None
    }
}

/// Computes the exact even-aligned crop rectangle `(x, y, w, h)` for the static fallback BMP
/// matching `DirectCompPresenter::compute_layout_rects_par` pixel-for-pixel so waking from
/// Zero-VRAM Deep Sleep produces 0.00% zoom/scale jump.
#[allow(clippy::too_many_arguments)]
fn compute_static_crop_rect(
    coded_w: u32,
    coded_h: u32,
    ap_x: u32,
    ap_y: u32,
    ap_w: u32,
    ap_h: u32,
    par: f64,
    mon_dims: Option<(u32, u32)>,
    scale_mode: ScaleMode,
    cover_offset_x: u8,
    cover_offset_y: u8,
) -> (u32, u32, u32, u32) {
    let mut x = ap_x;
    let mut y = ap_y;
    let mut w = ap_w;
    let mut h = ap_h;

    if scale_mode == ScaleMode::Cover {
        if let Some((mw, mh)) = mon_dims {
            let src_ar = (ap_w as f64 * par) / ap_h.max(2) as f64;
            let dst_ar = mw.max(2) as f64 / mh.max(2) as f64;
            if src_ar > dst_ar {
                let cw = (((ap_h as f64 * dst_ar / par).round() as u32).clamp(2, ap_w) & !1).max(2);
                let extra = ap_w.saturating_sub(cw);
                let frac = cover_offset_x.min(100) as f64 / 100.0;
                let left = (ap_x + ((extra as f64 * frac).round() as u32).min(extra)) & !1;
                x = left;
                w = cw;
            } else {
                let ch = (((ap_w as f64 * par / dst_ar).round() as u32).clamp(2, ap_h) & !1).max(2);
                let extra = ap_h.saturating_sub(ch);
                let frac = cover_offset_y.min(100) as f64 / 100.0;
                let top = (ap_y + ((extra as f64 * frac).round() as u32).min(extra)) & !1;
                y = top;
                h = ch;
            }
        }
    }

    let x = x.min(coded_w.saturating_sub(2));
    let y = y.min(coded_h.saturating_sub(2));
    let w = w.min(coded_w.saturating_sub(x)).max(2);
    let h = h.min(coded_h.saturating_sub(y)).max(2);
    (x, y, w, h)
}

#[inline]
fn apply_dim_channel(v: u8, dim_percent: u8) -> u8 {
    let scale = 100u32.saturating_sub(dim_percent.min(60) as u32);
    if scale >= 100 {
        v
    } else {
        ((v as u32 * scale + 50) / 100) as u8
    }
}

/// Writes a standard bottom-up 24-bit BMP of sub-region `(crop_x, crop_y, width, height)`
/// with optional `dim_percent` premultiply (matching `DirectCompPresenter::set_dim_percent`)
/// so Deep Sleep / wake never has a brightness flash.
#[allow(clippy::too_many_arguments)]
unsafe fn write_bgra_bmp_region(
    path: &Path,
    width: u32,
    height: u32,
    scan0: *const u8,
    pitch: i32,
    crop_x: u32,
    crop_y: u32,
    dim_percent: u8,
) -> std::io::Result<()> {
    let origin = scan0
        .offset(crop_y as isize * pitch as isize)
        .add(crop_x as usize * 4);
    write_bmp(path, width, height, |writer, row| {
        write_bgra_rows(writer, row, width, height, origin, pitch, dim_percent)
    })
}

fn write_bmp(
    path: &Path,
    width: u32,
    height: u32,
    write_rows: impl FnOnce(&mut BufWriter<File>, &mut [u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let row_bytes = ((width * 3 + 3) & !3) as usize;
    let img_size = row_bytes * height as usize;
    let file_size = 54 + img_size;

    let mut header = [0u8; 54];
    header[0] = b'B';
    header[1] = b'M';
    header[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    header[10..14].copy_from_slice(&54u32.to_le_bytes());
    header[14..18].copy_from_slice(&40u32.to_le_bytes());
    header[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    // Positive height = standard bottom-up DIB
    header[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    header[26..28].copy_from_slice(&1u16.to_le_bytes());
    header[28..30].copy_from_slice(&24u16.to_le_bytes());
    header[34..38].copy_from_slice(&(img_size as u32).to_le_bytes());

    let tmp = path.with_extension(format!("bmp.{}.tmp", std::process::id()));
    let f = File::create(&tmp)?;
    let mut writer = BufWriter::with_capacity(256 * 1024, f);
    let mut row = vec![0u8; row_bytes];
    let result = writer.write_all(&header)
        .and_then(|_| write_rows(&mut writer, &mut row))
        .and_then(|_| writer.flush());
    drop(writer);
    let result = result.and_then(|_| crate::config::atomic_replace_file(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

unsafe fn write_bgra_rows(
    writer: &mut BufWriter<File>,
    row: &mut [u8],
    width: u32,
    height: u32,
    scan0: *const u8,
    pitch: i32,
    dim_percent: u8,
) -> std::io::Result<()> {
    let clamped_dim = dim_percent.min(60);
    for y in (0..height as isize).rev() {
        let src_row = scan0.offset(y * pitch as isize);
        if clamped_dim == 0 {
            for x in 0..width as usize {
                let p = src_row.add(x * 4);
                row[x * 3] = *p;
                row[x * 3 + 1] = *p.add(1);
                row[x * 3 + 2] = *p.add(2);
            }
        } else {
            for x in 0..width as usize {
                let p = src_row.add(x * 4);
                row[x * 3] = apply_dim_channel(*p, clamped_dim);
                row[x * 3 + 1] = apply_dim_channel(*p.add(1), clamped_dim);
                row[x * 3 + 2] = apply_dim_channel(*p.add(2), clamped_dim);
            }
        }
        writer.write_all(row)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_snapshot_falls_back_if_player_drops_request() {
        let (mut sync, request) = StaticSync::channel(SYNC_GEN.load(Ordering::Acquire));
        assert!(!request.requested.load(Ordering::Acquire));
        drop(request);
        assert!(sync.wait_for_frame().is_none());
        assert!(!sync.requested.load(Ordering::Acquire));
        assert!(sync.receiver.is_none());
    }

    #[test]
    fn failed_readback_preserves_previous_bitmap() {
        let path = std::env::temp_dir().join(format!("tinyflow_strips_{}.bmp", std::process::id()));
        std::fs::write(&path, b"previous").unwrap();
        let result = write_bmp(&path, 2, 2, |writer, row| {
            writer.write_all(row)?;
            Err(std::io::Error::other("second strip failed"))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"previous");
        assert!(!path.with_extension(format!("bmp.{}.tmp", std::process::id())).exists());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    #[ignore = "requires Windows D3D11 video support and a local H.264 test clip"]
    fn static_snapshot_matches_independent_decode() {
        let path = std::env::var("TINYFLOW_TEST_VIDEO").unwrap_or_else(|_| {
            concat!(env!("CARGO_MANIFEST_DIR"), "/assets/default_sunset_waves_2k.mp4").to_owned()
        });
        assert!(Path::new(&path).is_file(), "missing video fixture: {path}");
        let base = std::env::temp_dir().join(format!("tinyflow_snapshot_{}", std::process::id()));
        let shared = base.with_extension("shared.bmp");
        let separate = base.with_extension("separate.bmp");
        let direct = base.with_extension("direct.bmp");
        let dims = Some((3200, 2000));
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            MFStartup(MF_VERSION, MFSTARTUP_LITE).unwrap();
            {
                let gpu = GpuContext::new_for_display(true, None).expect("D3D11 GPU unavailable");
                assert!(gpu.has_video_support, "D3D11 video processing unavailable");
                let mut decoder = VideoDecoder::open_for_playback(&path, &gpu).unwrap();
                let frame = decoder.read_next_frame(&gpu).unwrap().expect("missing first frame");
                let (mut sync, request) = StaticSync::channel(SYNC_GEN.load(Ordering::Acquire));
                let original_texture = frame.texture.as_raw() as usize;
                thread::scope(|scope| {
                    let gpu_ref = &gpu;
                    let output = &shared;
                    let receiver = scope.spawn(move || {
                        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
                        assert!(!frame_cached(output));
                        let snapshot = sync.wait_for_frame().expect("first-frame handoff failed");
                        assert_ne!(snapshot.texture.as_raw() as usize, original_texture);
                        assert_eq!(snapshot.texture_desc.ArraySize, 1);
                        export_gpu_frame(
                            gpu_ref, &snapshot, output, ScaleMode::Cover, 50, 50, 20, dims,
                        ).unwrap();
                        drop(snapshot);
                        assert!(frame_cached(output));
                        CoUninitialize();
                    });
                    let start = std::time::Instant::now();
                    while !request.requested.load(Ordering::Acquire) {
                        assert!(start.elapsed() < Duration::from_secs(2), "exporter did not start");
                        thread::yield_now();
                    }
                    request.capture(&gpu, &frame);
                    drop(frame);
                    drop(decoder);
                    receiver.join().unwrap();
                });
                extract_first_frame_bmp_gpu(
                    &gpu, &path, &separate, ScaleMode::Cover, 50, 50, 20, dims,
                ).unwrap();
                // Reference the decoder's original slice directly so a bad
                // snapshot copy cannot pass by matching another bad copy.
                let (_decoder, frame) = decode_first_gpu_frame(&gpu, &path).unwrap();
                let (target, desc) = render_gpu_frame(
                    &gpu, &StaticFrame::from_frame(&frame), ScaleMode::Cover, 50, 50, dims,
                ).unwrap();
                // Exercise the full CopyResource path as the reference for
                // the two strip-based exports, including a partial top strip.
                write_gpu_bmp(&gpu, &target, desc, &direct, 20, desc.Height).unwrap();
            }
            MFShutdown().unwrap();
            CoUninitialize();
        }
        let reference = std::fs::read(&direct).unwrap();
        std::fs::remove_file(direct).unwrap();
        assert!(reference.len() > 54);
        for output in [shared, separate] {
            let actual = std::fs::read(&output).unwrap();
            std::fs::remove_file(&output).unwrap();
            assert!(actual == reference, "first-frame BMP differs from direct decode: {output:?}");
        }
    }

    #[test]
    fn detects_tinyflow_fallback_bmp_paths() {
        assert!(is_tinyflow_fallback_path(
            r"C:\Users\1\AppData\Local\TinyFlow\static_fallback.bmp"
        ));
        assert!(is_tinyflow_fallback_path(
            r"C:\Users\1\AppData\Local\TinyFlow\static_fallback_1.bmp"
        ));
        assert!(is_tinyflow_fallback_path(
            r"C:\Users\1\AppData\Local\TinyFlow\frames\frame_0123456789abcdef.bmp"
        ));
        assert!(!is_tinyflow_fallback_path(
            r"C:\Windows\Web\Wallpaper\Windows\img0.jpg"
        ));
    }

    #[test]
    fn static_crop_strips_1088_padding_and_matches_live_cover_crop_exactly() {
        // 2560x1080 display inside 2560x1088 coded H.264 buffer on 3200x2000 (16:10) display:
        // must crop to 1728x1080 (NOT 2560x1088) so live video & static fallback have 0% scale jump!
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Cover, 50, 50),
            (416, 0, 1728, 1080)
        );
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Cover, 0, 50),
            (0, 0, 1728, 1080)
        );
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Cover, 100, 50),
            (832, 0, 1728, 1080)
        );
        // Contain mode still strips the 8px bottom macroblock padding (1088 -> 1080)
        assert_eq!(
            compute_static_crop_rect(2560, 1088, 0, 0, 2560, 1080, 1.0, Some((3200, 2000)), ScaleMode::Contain, 50, 50),
            (0, 0, 2560, 1080)
        );
    }

    #[test]
    fn dim_premultiply_scales_channels_accurately_and_clamps_at_60() {
        assert_eq!(apply_dim_channel(200, 0), 200);
        assert_eq!(apply_dim_channel(200, 25), 150);
        assert_eq!(apply_dim_channel(200, 60), 80);
        // Clamped to presenter max 60%
        assert_eq!(apply_dim_channel(200, 90), 80);
    }

    #[test]
    fn frame_cache_key_distinguishes_dim_offset_and_mtime() {
        let base = compute_frame_cache_key(
            r"D:\Wallpapers\scene.mp4",
            10_000,
            1_700_000_000,
            ScaleMode::Cover,
            50,
            50,
            0,
            Some((2560, 1440)),
        );
        let dimmed = compute_frame_cache_key(
            r"D:\Wallpapers\scene.mp4",
            10_000,
            1_700_000_000,
            ScaleMode::Cover,
            50,
            50,
            25,
            Some((2560, 1440)),
        );
        let shifted = compute_frame_cache_key(
            r"D:\Wallpapers\scene.mp4",
            10_000,
            1_700_000_000,
            ScaleMode::Cover,
            75,
            50,
            0,
            Some((2560, 1440)),
        );
        let shifted_y = compute_frame_cache_key(
            r"D:\Wallpapers\scene.mp4",
            10_000,
            1_700_000_000,
            ScaleMode::Cover,
            50,
            20,
            0,
            Some((2560, 1440)),
        );
        let updated = compute_frame_cache_key(
            r"D:\Wallpapers\scene.mp4",
            10_000,
            1_700_000_123,
            ScaleMode::Cover,
            50,
            50,
            0,
            Some((2560, 1440)),
        );
        assert_ne!(base, dimmed);
        assert_ne!(base, shifted);
        assert_ne!(base, shifted_y);
        assert_ne!(base, updated);
    }

    #[test]
    fn prune_frame_cache_evicts_oldest_files_beyond_limit() {
        let dir = std::env::temp_dir().join(format!(
            "tinyflow_frame_cache_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let keep = dir.join("frame_0000000000000004.bmp");
        for i in 0..5u32 {
            let p = dir.join(format!("frame_{i:016x}.bmp"));
            std::fs::write(&p, vec![0u8; 256]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        prune_frame_cache(&dir, &keep, 3, 1024 * 1024);

        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(remaining.len(), 3);
        assert!(keep.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
