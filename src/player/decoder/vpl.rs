//! Optional direct H.264 decoding on Intel D3D11 devices. Media Foundation
//! still demuxes the original stream and provides its exact presentation clock.
//! The external allocator exposes one NV12 array to both VPL and DXGI.

mod abi;

use std::cell::UnsafeCell;
use std::ptr::null_mut;
use std::sync::{atomic::Ordering, Arc};
use windows::core::{Interface, Result, HSTRING};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_DECODER, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::{
    IMFSample, IMFSourceReader, MFCreateDXGISurfaceBuffer, MFCreateSample,
    MFCreateSourceReaderFromURL, MFVideoFormat_H264, MF_MT_SUBTYPE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
};

use super::{GpuContext, MediaMetrics};
use abi::*;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn require(condition: bool) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(E_FAIL.into())
    }
}

struct Session {
    api: Api,
    handle: Handle,
}

impl Session {
    unsafe fn new(gpu: &GpuContext) -> Result<Self> {
        let api = Api::load()?;
        let mut handle = null_mut();
        let mut version = (1 << 16) | 35;
        let status = (api.init)(HARDWARE_D3D11, &mut version, &mut handle);
        require(!handle.is_null())?;
        let session = Self { api, handle };
        require(status == 0)?;
        require((session.api.device)(handle, DEVICE_D3D11, gpu.device.as_raw()) == 0)?;
        Ok(session)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            (self.api.close)(self.handle);
        }
    }
}

struct Pool {
    texture: ID3D11Texture2D,
    ids: Box<[Handle]>,
    info: FrameInfo,
}

fn same_layout(a: &FrameInfo, b: &FrameInfo) -> bool {
    a.width == b.width
        && a.height == b.height
        && a.fourcc == b.fourcc
        && a.crop_x == b.crop_x
        && a.crop_y == b.crop_y
        && a.crop_w == b.crop_w
        && a.crop_h == b.crop_h
        && a.structure == b.structure
        && a.chroma == b.chroma
        && a.depth == b.depth
        && a.chroma_depth == b.chroma_depth
        && a.shift == b.shift
}

unsafe extern "C" fn alloc(context: Handle, request: *mut Request, response: *mut Response) -> i32 {
    if context.is_null() || request.is_null() || response.is_null() {
        return UNSUPPORTED;
    }
    let pool = &*context.cast::<Pool>();
    let req = &*request;
    if req.min as usize > pool.ids.len()
        || req.kind & EXTERNAL_DECODE_TARGET != EXTERNAL_DECODE_TARGET
        || !same_layout(&req.info, &pool.info)
    {
        return UNSUPPORTED;
    }
    (*response).id = req.id;
    (*response).mids = pool.ids.as_ptr().cast_mut();
    (*response).count = pool.ids.len() as u16;
    0
}

unsafe extern "C" fn no_map(_: Handle, _: Handle, _: Handle) -> i32 {
    UNSUPPORTED
}

// D3D11 GetHDL returns a borrowed mfxHDLPair (texture, array slice).
// The pool holds the texture until after MFXClose, including during Free.
unsafe extern "C" fn get_handle(context: Handle, id: Handle, handle: *mut Handle) -> i32 {
    if context.is_null() || handle.is_null() {
        return UNSUPPORTED;
    }
    let pool = &*context.cast::<Pool>();
    let index = (id as usize).wrapping_sub(1);
    if index >= pool.ids.len() {
        return UNSUPPORTED;
    }
    handle.write(pool.texture.as_raw());
    handle.add(1).write(index as Handle);
    0
}

unsafe extern "C" fn free(_: Handle, _: *mut Response) -> i32 {
    0
}

impl Pool {
    unsafe fn new(gpu: &GpuContext, info: FrameInfo, count: usize) -> Result<Box<Self>> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: info.width.into(),
            Height: info.height.into(),
            MipLevels: 1,
            ArraySize: count as u32,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_DECODER.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        gpu.device
            .CreateTexture2D(&desc, None, Some(&mut texture))?;
        Ok(Box::new(Self {
            texture: texture.ok_or(E_FAIL)?,
            ids: (1..=count).map(|n| n as Handle).collect(),
            info,
        }))
    }

    fn allocator(&mut self) -> Box<Allocator> {
        Box::new(Allocator {
            reserved: [0; 4],
            context: std::ptr::from_mut(self).cast(),
            alloc,
            lock: no_map,
            unlock: no_map,
            get: get_handle,
            free,
        })
    }
}

// The source reader supplies one compressed access unit per sample in decode
// order. Reorder by its original 100 ns presentation timestamp. In decoded
// order mode VPL does not guarantee timestamps on the output surfaces.
enum Picture {
    Compressed(IMFSample),
    Decoded(usize),
}

#[derive(Default)]
struct Input {
    storage: Vec<u8>,
    pictures: Vec<(i64, Picture)>,
    last_pts: Option<i64>,
    eof: bool,
}

impl Input {
    unsafe fn fill(&mut self, reader: &IMFSourceReader, depth: usize) -> Result<()> {
        for _ in 0..64 {
            if self.eof || self.pictures.len() > depth {
                return Ok(());
            }
            let mut sample = None;
            let mut flags = 0;
            let mut pts = 0;
            reader.ReadSample(
                VIDEO,
                0,
                None,
                Some(&mut flags),
                Some(&mut pts),
                Some(&mut sample),
            )?;
            let changed = MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
                | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0
                | MF_SOURCE_READERF_ERROR.0;
            require(flags & changed as u32 == 0)?;
            self.eof = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
            if let Some(sample) = sample {
                self.push(pts, Picture::Compressed(sample))?;
            }
        }
        Err(E_FAIL.into())
    }

    fn push(&mut self, pts: i64, picture: Picture) -> Result<()> {
        require(
            pts >= 0
                && self.last_pts.is_none_or(|prev| prev < pts)
                && self.pictures.iter().all(|(t, _)| *t != pts),
        )?;
        self.pictures.push((pts, picture));
        Ok(())
    }

    fn next_index(&self) -> Option<usize> {
        self.pictures
            .iter()
            .enumerate()
            .min_by_key(|(_, (t, _))| t)
            .map(|(i, _)| i)
    }

    // Only compressed bytes enter CPU memory. Keep the 32-byte aligned buffer
    // stable from the first decode attempt until its sync point completes.
    unsafe fn packet(&mut self, index: usize) -> Result<Bitstream> {
        let Some((pts, Picture::Compressed(sample))) = self.pictures.get(index) else {
            return Err(E_FAIL.into());
        };
        let buffer = sample.ConvertToContiguousBuffer()?;
        let size = buffer.GetCurrentLength()?;
        require((1..=32 * 1024 * 1024).contains(&size))?;
        let needed = size as usize + 32;
        if self.storage.len() < needed {
            self.storage.resize(needed, 0);
        }
        let start = self.storage.as_mut_ptr();
        let data = start.add(start.align_offset(32));
        let mut source = null_mut();
        let mut len = 0;
        buffer.Lock(&mut source, None, Some(&mut len))?;
        let valid = !source.is_null() && len == size;
        if valid {
            std::ptr::copy_nonoverlapping(source, data, len as usize);
        }
        buffer.Unlock()?;
        require(valid)?;
        Ok(Bitstream {
            dts: -1,
            pts: ((*pts as u128 * 9 + 500) / 1000) as u64,
            data,
            len,
            capacity: len,
            flags: COMPLETE_FRAME,
            ..Default::default()
        })
    }
}

// Drop order matters: close the session before its callback table, D3D
// array, surface descriptors and compressed input storage are released.
pub(super) struct Decoder {
    session: Session,
    allocator: Box<Allocator>,
    pool: Box<Pool>,
    surfaces: Box<[UnsafeCell<Surface>]>,
    input: Input,
    params: Params,
    signal: VideoSignal,
    cursor: usize,
    leases: Vec<Arc<()>>,
    failed: bool,
    pending: Option<(usize, Handle)>,
    lookahead: usize,
}

impl Decoder {
    pub(super) fn open(
        path: &str,
        gpu: &GpuContext,
        source: &IMFSourceReader,
        metrics: &MediaMetrics,
        fps_limit: f64,
    ) -> Result<(IMFSourceReader, Self)> {
        require(
            metrics.format == DXGI_FORMAT_NV12
                && !metrics.color_space.is_bt2020()
                && metrics.width.max(metrics.height) >= 3200
                && metrics.width.min(metrics.height) >= 1600
                && metrics.width.max(metrics.height) <= 4096
                && metrics.width.min(metrics.height) <= 2304
                && gpu.is_intel_adapter()
                && std::path::Path::new(path).is_file(),
        )?;
        unsafe {
            require(
                source
                    .GetNativeMediaType(VIDEO, 0)?
                    .GetGUID(&MF_MT_SUBTYPE)?
                    == MFVideoFormat_H264,
            )?;
            // Use a separate demux-only reader. The DXGI manager on the
            // fallback reader can prevent negotiating compressed output.
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), None)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;
            let native = reader.GetNativeMediaType(VIDEO, 0)?;
            require(native.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_H264)?;
            reader.SetCurrentMediaType(VIDEO, None, &native)?;
            let mut input = Input::default();
            input.fill(&reader, 0)?;
            let mut header = input.packet(0)?;
            let session = Session::new(gpu)?;
            let mut params = Params::default();
            params.codec = AVC;
            params.async_depth = 1;
            params.io = OUT_VIDEO_MEMORY;
            let signal =
                params.with_signal(|p| (session.api.header)(session.handle, &mut header, p))?;
            let info = params.info;
            require(
                info.fourcc == NV12
                    && info.structure == 1
                    && info.chroma == 1
                    && info.depth <= 8
                    && info.chroma_depth <= 8
                    && u32::from(info.crop_w) == metrics.width
                    && u32::from(info.crop_h) == metrics.height
                    && u32::from(info.crop_x) == metrics.offset_x
                    && u32::from(info.crop_y) == metrics.offset_y
                    && info.width <= 4096
                    && info.height <= 4096
                    && u32::from(info.width) >= metrics.width.saturating_add(metrics.offset_x)
                    && u32::from(info.height) >= metrics.height.saturating_add(metrics.offset_y),
            )?;
            params.async_depth = 1;
            params.io = OUT_VIDEO_MEMORY;
            require((1..=6).contains(&params.buffering))?;
            params.decoded_order = 1;
            let mut request = Request::default();
            require((session.api.query)(session.handle, &mut params, &mut request) == 0)?;
            // When cadence drops frames, the current display can remain pinned
            // for several consecutive decodes. Reserve one extra slot then.
            let count =
                usize::from(request.suggested) + usize::from(metrics.frame_rate.fps() > fps_limit);
            require(
                params.decoded_order == 1
                    && request.suggested >= request.min
                    && (3..=8).contains(&count)
                    && same_layout(&request.info, &info),
            )?;
            let mut pool = Pool::new(gpu, info, count)?;
            let surfaces = pool
                .ids
                .iter()
                .map(|&mid| {
                    UnsafeCell::new(Surface {
                        info,
                        mid,
                        ..Default::default()
                    })
                })
                .collect();
            let mut decoder = Self {
                session,
                allocator: pool.allocator(),
                pool,
                surfaces,
                input,
                cursor: 0,
                failed: false,
                pending: None,
                lookahead: usize::from(params.buffering.saturating_sub(1)).clamp(
                    1,
                    if metrics.frame_rate.fps() > 30.0 {
                        3
                    } else {
                        2
                    },
                ),
                params,
                signal,
                leases: (0..count).map(|_| Arc::new(())).collect(),
            };
            let session = &decoder.session;
            require((session.api.allocator)(session.handle, &mut *decoder.allocator) == 0)?;
            require((session.api.start)(session.handle, &mut decoder.params) == 0)?;
            Ok((reader, decoder))
        }
    }

    pub(super) fn reset(&mut self, positioned: bool) {
        let completed = self.synchronize().is_ok();
        let session = &self.session;
        self.failed = self.failed
            || !completed
            || !positioned
            || unsafe { (session.api.reset)(session.handle, &mut self.params) != 0 };
        self.input.pictures.clear();
        self.input.last_pts = None;
        self.input.eof = false;
    }

    // A returned frame and the last successful presentation may both retain a slice.
    pub(super) fn retain(&self, index: u32) -> Result<Arc<()>> {
        self.leases
            .get(index as usize)
            .cloned()
            .ok_or_else(|| E_FAIL.into())
    }

    fn available_surface(&mut self) -> Option<usize> {
        for _ in 0..self.surfaces.len() {
            let index = self.cursor;
            self.cursor = (index + 1) % self.surfaces.len();
            let surface = self.surfaces[index].get();
            // The driver owns Locked while it retains reference pictures.
            if Arc::strong_count(&self.leases[index]) == 1
                && !self
                    .input
                    .pictures
                    .iter()
                    .any(|(_, pic)| matches!(pic, Picture::Decoded(i) if *i == index))
                && unsafe { (*surface).locked.load(Ordering::Acquire) == 0 }
            {
                return Some(index);
            }
        }
        None
    }

    pub(super) fn read(&mut self, reader: &IMFSourceReader) -> Result<Option<(IMFSample, i64)>> {
        require(!self.failed)?;
        // Use compressed samples for the full AVC reorder window. Decode
        // only a short lead, leaving at most one sync point outstanding while
        // the presenter waits for the next frame deadline.
        unsafe {
            self.input.fill(reader, self.params.buffering.into())?;
        }
        self.synchronize()?;
        let Some(next) = self.input.next_index() else {
            return Ok(None);
        };
        let last = next.max(self.lookahead).min(self.input.pictures.len() - 1);
        for i in 0..=last {
            if matches!(self.input.pictures[i].1, Picture::Decoded(_)) {
                continue;
            }
            let Some(index) = self.available_surface() else {
                // Pre-fetch is optional. Only an unavailable required frame
                // needs to hand decoding back to Media Foundation.
                require(i > next)?;
                break;
            };
            let packet = unsafe { self.input.packet(i)? };
            self.submit(index, packet)?;
            self.input.pictures[i].1 = Picture::Decoded(index);
            if i <= next || i < last {
                self.synchronize()?;
            }
        }
        let (pts, Picture::Decoded(index)) = self.input.pictures.remove(next) else {
            return Err(E_FAIL.into());
        };
        self.input.last_pts = Some(pts);
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(
                &ID3D11Texture2D::IID,
                &self.pool.texture,
                index as u32,
                false,
            )?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            Ok(Some((sample, pts)))
        }
    }

    fn submit(&mut self, index: usize, mut packet: Bitstream) -> Result<()> {
        let surface = self.surfaces[index].get();
        let session = &self.session;
        for _ in 0..32 {
            let mut output = null_mut();
            let mut sync = null_mut();
            let status = unsafe {
                (session.api.decode)(session.handle, &mut packet, surface, &mut output, &mut sync)
            };
            match status {
                DEVICE_BUSY => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                PARAM_CHANGED => {
                    // A repeated SPS can trigger this warning even on a fixed
                    // stream. Continue only with identical layout and colour.
                    let mut current = Params::default();
                    let signal = current
                        .with_signal(|p| unsafe { (session.api.parameters)(session.handle, p) })?;
                    require(
                        signal == self.signal
                            && same_layout(&current.info, &self.pool.info)
                            && current.buffering == self.params.buffering
                            && current.info.par_w == self.pool.info.par_w
                            && current.info.par_h == self.pool.info.par_h
                            && current.info.rate_n == self.pool.info.rate_n
                            && current.info.rate_d == self.pool.info.rate_d
                            && output.is_null()
                            && sync.is_null()
                            && packet.len > 0,
                    )?;
                    continue;
                }
                0 => {}
                _ => return Err(E_FAIL.into()),
            }
            // Reject streams that do not produce exactly one complete picture
            // per access unit. MF resumes from the last returned PTS.
            require(!sync.is_null() && output == surface && packet.len == 0)?;
            self.pending = Some((index, sync));
            return Ok(());
        }
        Err(E_FAIL.into())
    }

    fn synchronize(&mut self) -> Result<()> {
        let Some((index, sync)) = self.pending.take() else {
            return Ok(());
        };
        let session = &self.session;
        let output = self.surfaces[index].get();
        unsafe {
            require((session.api.sync)(session.handle, sync, 500) == 0)?;
            require(
                (*output).mid == self.pool.ids[index]
                    && (*output).corrupt == 0
                    && same_layout(&(*output).info, &self.pool.info),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_variable_pts_without_rounding_or_reordering_decode_dependencies() {
        let mut input = Input::default();
        for (idx, pts) in [0, 1_001_001, 667_333, 333_667].into_iter().enumerate() {
            input.push(pts, Picture::Decoded(idx)).unwrap();
        }
        assert!(input.push(333_667, Picture::Decoded(4)).is_err());
        for expected in [0, 333_667, 667_333, 1_001_001] {
            let i = input.next_index().unwrap();
            let (pts, _) = input.pictures.remove(i);
            assert_eq!(pts, expected);
            input.last_pts = Some(pts);
        }
        assert!(input.next_index().is_none());
        assert!(input.push(1_001_000, Picture::Decoded(0)).is_err());
    }

    #[test]
    fn changed_bit_depth_and_crops_cannot_reuse_the_original_pool() {
        let mut original = FrameInfo::default();
        original.depth = 8;
        original.crop_w = 3840;
        let mut changed = original;
        changed.depth = 10;
        assert!(!same_layout(&original, &changed));
        changed = original;
        changed.crop_w = 3838;
        assert!(!same_layout(&original, &changed));
    }
}
