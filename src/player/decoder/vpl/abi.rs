//! Narrow x64 C ABI for the system oneVPL dispatcher (API 1.35 compatibility).
//! Layouts follow Intel libvpl's mfxcommon.h, mfxstructures.h and mfxvideo.h.
//! Unused and reserved fields must stay zero.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use windows::core::{s, w, Result};
use windows::Win32::Foundation::{FreeLibrary, E_FAIL, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

pub(super) type Handle = *mut c_void;
pub(super) const AVC: u32 = u32::from_le_bytes(*b"AVC ");
pub(super) const NV12: u32 = u32::from_le_bytes(*b"NV12");
pub(super) const OUT_VIDEO_MEMORY: u16 = 0x10;
pub(super) const HARDWARE_D3D11: u32 = 0x302;
pub(super) const DEVICE_D3D11: u32 = 3;
pub(super) const EXTERNAL_DECODE_TARGET: u16 = 0x212;
pub(super) const COMPLETE_FRAME: u16 = 1;
pub(super) const UNSUPPORTED: i32 = -3;
pub(super) const DEVICE_BUSY: i32 = 2;
pub(super) const PARAM_CHANGED: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct FrameInfo {
    pub reserved: [u32; 4],
    channel: u16,
    pub depth: u16,
    pub chroma_depth: u16,
    pub shift: u16,
    id: [u16; 4],
    pub fourcc: u32,
    pub width: u16,
    pub height: u16,
    pub crop_x: u16,
    pub crop_y: u16,
    pub crop_w: u16,
    pub crop_h: u16,
    pub rate_n: u32,
    pub rate_d: u32,
    padding: u16,
    pub par_w: u16,
    pub par_h: u16,
    pub structure: u16,
    pub chroma: u16,
    tail: u16,
}

#[repr(C, align(8))]
#[derive(Default)]
pub(super) struct Params {
    pub reserved: [u16; 7],
    pub async_depth: u16,
    prefix: [u32; 8],
    pub info: FrameInfo,
    pub codec: u32,
    pub profile: u16,
    level: u16,
    threads: u16,
    pub decoded_order: u16,
    pub pic: u16,
    timing: u16,
    groups: u16,
    pub buffering: u16,
    options: [u16; 24],
    protected: u16,
    pub io: u16,
    padding: u32,
    pub ext: *mut *mut VideoSignal,
    pub num_ext: u16,
    tail: u16,
}

#[repr(C)]
#[derive(PartialEq, Eq)]
pub(super) struct VideoSignal {
    id: u32,
    size: u32,
    format: u16,
    full_range: u16,
    description_present: u16,
    primaries: u16,
    transfer: u16,
    matrix: u16,
}

impl Params {
    // The extension array is borrowed only for the synchronous query.
    pub fn with_signal(&mut self, call: impl FnOnce(&mut Self) -> i32) -> Result<VideoSignal> {
        let mut signal = VideoSignal {
            id: u32::from_le_bytes(*b"VSIN"),
            size: size_of::<VideoSignal>() as u32,
            format: 0,
            full_range: 0,
            description_present: 0,
            primaries: 0,
            transfer: 0,
            matrix: 0,
        };
        let mut ptr = std::ptr::from_mut(&mut signal);
        self.ext = &mut ptr;
        self.num_ext = 1;
        let status = call(self);
        self.ext = std::ptr::null_mut();
        self.num_ext = 0;
        if status != 0 {
            return Err(E_FAIL.into());
        }
        Ok(signal)
    }
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Request {
    pub id: u32,
    pub reserved: [u32; 3],
    pub info: FrameInfo,
    pub kind: u16,
    pub min: u16,
    pub suggested: u16,
    pub pad: u16,
}

#[repr(C)]
#[derive(Default, Copy, Clone)]
pub(super) struct Bitstream {
    pub reserved: [u32; 6],
    pub dts: i64,
    pub pts: u64,
    pub data: *mut u8,
    pub offset: u32,
    pub len: u32,
    pub capacity: u32,
    pub pic: u16,
    pub ty: u16,
    pub flags: u16,
    pub pad: u16,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Surface {
    pub reserved: [u64; 2],
    pub info: FrameInfo,
    pub padding: u32,
    pub ext: [u64; 4],
    pub pts: u64,
    pub order: u32,
    pub locked: std::sync::atomic::AtomicU16,
    pub pitch: u16,
    pub planes: [usize; 4],
    pub mid: Handle,
    pub corrupt: u16,
    pub flags: u16,
    pub tail: u32,
}

#[repr(C)]
pub(super) struct Response {
    pub id: u32,
    pub reserved: [u32; 3],
    pub mids: *mut Handle,
    pub count: u16,
    pad: [u16; 3],
}

#[repr(C)]
pub(super) struct Allocator {
    pub reserved: [u32; 4],
    pub context: Handle,
    pub alloc: unsafe extern "C" fn(Handle, *mut Request, *mut Response) -> i32,
    pub lock: unsafe extern "C" fn(Handle, Handle, Handle) -> i32,
    pub unlock: unsafe extern "C" fn(Handle, Handle, Handle) -> i32,
    pub get: unsafe extern "C" fn(Handle, Handle, *mut Handle) -> i32,
    pub free: unsafe extern "C" fn(Handle, *mut Response) -> i32,
}

const _: () = {
    assert!(size_of::<FrameInfo>() == 68 && offset_of!(FrameInfo, fourcc) == 32);
    assert!(
        size_of::<Params>() == 208
            && offset_of!(Params, codec) == 116
            && offset_of!(Params, decoded_order) == 126
            && offset_of!(Params, buffering) == 134
            && offset_of!(Params, io) == 186
            && offset_of!(Params, ext) == 192
            && offset_of!(Params, num_ext) == 200
    );
    assert!(size_of::<VideoSignal>() == 20);
    assert!(
        size_of::<Surface>() == 184
            && offset_of!(Surface, locked) == 132
            && offset_of!(Surface, mid) == 168
    );
    assert!(size_of::<Bitstream>() == 72 && offset_of!(Bitstream, data) == 40);
    assert!(size_of::<Request>() == 92 && offset_of!(Request, min) == 86);
    assert!(size_of::<Response>() == 32 && offset_of!(Response, mids) == 16);
    assert!(size_of::<Allocator>() == 64 && offset_of!(Allocator, get) == 48);
};

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

// Resolve the complete ABI before starting a session. The owning library
// outlives every function pointer and is also released on a missing symbol.
macro_rules! dispatcher {
    ($($field:ident: $symbol:literal ($($arg:ty),*)),+ $(,)?) => {
        pub(super) struct Api {
            _library: Library,
            $(pub $field: unsafe extern "C" fn($($arg),*) -> i32,)+
        }
        impl Api {
            pub unsafe fn load() -> Result<Self> {
                let library = Library(LoadLibraryExW(
                    w!("libvpl.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32,
                )?);
                Ok(Self {
                    $($field: std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        unsafe extern "C" fn($($arg),*) -> i32,
                    >(
                        GetProcAddress(library.0, s!($symbol)).ok_or(E_FAIL)?
                    ),)+
                    _library: library,
                })
            }
        }
    }
}
dispatcher! {
    init: "MFXInit"(u32, *mut u32, *mut Handle),
    close: "MFXClose"(Handle),
    device: "MFXVideoCORE_SetHandle"(Handle, u32, Handle),
    allocator: "MFXVideoCORE_SetFrameAllocator"(Handle, *mut Allocator),
    header: "MFXVideoDECODE_DecodeHeader"(Handle, *mut Bitstream, *mut Params),
    query: "MFXVideoDECODE_QueryIOSurf"(Handle, *mut Params, *mut Request),
    start: "MFXVideoDECODE_Init"(Handle, *mut Params),
    reset: "MFXVideoDECODE_Reset"(Handle, *mut Params),
    parameters: "MFXVideoDECODE_GetVideoParam"(Handle, *mut Params),
    decode: "MFXVideoDECODE_DecodeFrameAsync"(
        Handle, *mut Bitstream, *mut Surface, *mut *mut Surface, *mut Handle
    ),
    sync: "MFXVideoCORE_SyncOperation"(Handle, Handle, u32),
}
