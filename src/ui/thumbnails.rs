use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use windows::core::{HSTRING, Interface};
use windows::Win32::Foundation::{HWND, LPARAM, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
    SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_THUMBNAIL_READY: u32 = WM_APP + 40;

pub struct ThumbnailImage {
    pub path: String,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA pixel bytes ready for ID2D1DeviceContext::CreateBitmap.
    pub bgra: Vec<u8>,
}

/// Asynchronous Windows Shell video thumbnail extractor (zero decoding code needed).
pub struct ThumbnailLoader {
    req_tx: Sender<String>,
    res_rx: Receiver<ThumbnailImage>,
    requested: HashSet<String>,
    pub cache: HashMap<String, Option<(u32, u32, Vec<u8>)>>,
}

impl ThumbnailLoader {
    pub fn new(notify_hwnd: HWND) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<String>();
        let (res_tx, res_rx) = mpsc::channel::<ThumbnailImage>();
        let hwnd_raw = notify_hwnd.0 as isize;

        thread::Builder::new()
            .name("tinyflow-thumbs".to_string())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                }
                while let Ok(path) = req_rx.recv() {
                    if let Some((w, h, bgra)) = extract_shell_thumbnail(&path, 320, 180) {
                        let _ = res_tx.send(ThumbnailImage {
                            path,
                            width: w,
                            height: h,
                            bgra,
                        });
                        if hwnd_raw != 0 {
                            unsafe {
                                let _ = PostMessageW(
                                    HWND(hwnd_raw as *mut _),
                                    WM_THUMBNAIL_READY,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                }
                unsafe {
                    CoUninitialize();
                }
            })
            .ok();

        Self {
            req_tx,
            res_rx,
            requested: HashSet::new(),
            cache: HashMap::new(),
        }
    }

    pub fn request(&mut self, path: &str) {
        if path.is_empty() || self.requested.contains(path) {
            return;
        }
        self.requested.insert(path.to_string());
        let _ = self.req_tx.send(path.to_string());
    }

    pub fn poll_ready(&mut self) -> Vec<ThumbnailImage> {
        let mut ready = Vec::new();
        while let Ok(img) = self.res_rx.try_recv() {
            self.cache.insert(
                img.path.clone(),
                Some((img.width, img.height, img.bgra.clone())),
            );
            ready.push(img);
        }
        ready
    }
}

fn extract_shell_thumbnail(path: &str, max_w: i32, max_h: i32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let hpath = HSTRING::from(path);
        let item: IShellItem = SHCreateItemFromParsingName(&hpath, None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let size = SIZE {
            cx: max_w,
            cy: max_h,
        };

        let hbmp = factory
            .GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)
            .or_else(|_| factory.GetImage(size, SIIGBF_BIGGERSIZEOK))
            .ok()?;

        let pixels = hbitmap_to_bgra(hbmp);
        let _ = DeleteObject(hbmp);
        pixels
    }
}

unsafe fn hbitmap_to_bgra(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bmp = BITMAP::default();
    if GetObjectW(
        hbmp,
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bmp as *mut _ as *mut _),
    ) == 0
    {
        return None;
    }

    let w = bmp.bmWidth.max(1) as u32;
    let h = bmp.bmHeight.unsigned_abs().max(1);
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut data = vec![0u8; (w * h * 4) as usize];
    let hdc = CreateCompatibleDC(None);
    let lines = GetDIBits(
        hdc,
        hbmp,
        0,
        h,
        Some(data.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(hdc);
    if lines == 0 {
        return None;
    }

    // Ensure opaque alpha for video poster frames (Shell video thumbnails sometimes leave alpha = 0).
    let mut any_alpha = false;
    for chunk in data.chunks_exact(4) {
        if chunk[3] != 0 {
            any_alpha = true;
            break;
        }
    }
    if !any_alpha {
        for chunk in data.chunks_exact_mut(4) {
            chunk[3] = 255;
        }
    }

    Some((w, h, data))
}
