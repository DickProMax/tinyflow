use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::config::AppConfig;

#[repr(C)]
struct ExceptionRecord {
    exception_code: u32,
    exception_flags: u32,
    exception_record: *const ExceptionRecord,
    exception_address: *const std::ffi::c_void,
}

#[repr(C)]
struct ExceptionPointers {
    exception_record: *const ExceptionRecord,
    _context_record: *const std::ffi::c_void,
}

#[link(name = "kernel32")]
extern "system" {
    fn SetUnhandledExceptionFilter(
        filter: Option<unsafe extern "system" fn(*const ExceptionPointers) -> i32>,
    ) -> *const std::ffi::c_void;
}

static CRASH_LOG_PATH_W: OnceLock<Vec<u16>> = OnceLock::new();

pub fn install() {
    let dir = AppConfig::config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("last_crash.txt");
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let _ = CRASH_LOG_PATH_W.set(wide);
    unsafe {
        SetUnhandledExceptionFilter(Some(tinyflow_unhandled_exception_filter));
    }
}

/// Zero-heap-allocation crash summary writer (`%LOCALAPPDATA%\TinyFlow\last_crash.txt`).
/// Records only version, Win32 exception code, module-relative RVA, and PID (zero user paths).
unsafe extern "system" fn tinyflow_unhandled_exception_filter(
    info: *const ExceptionPointers,
) -> i32 {
    use std::io::Write;
    use windows::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, WriteFile, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
    };

    if let Some(wide) = CRASH_LOG_PATH_W.get() {
        let (code, addr) = if !info.is_null() && !(*info).exception_record.is_null() {
            let rec = &*(*info).exception_record;
            (rec.exception_code, rec.exception_address as usize)
        } else {
            (0u32, 0usize)
        };
        let base = GetModuleHandleW(None).map(|h| h.0 as usize).unwrap_or(0);
        let rva = addr.saturating_sub(base);
        let pid = std::process::id();

        let mut buf = [0u8; 256];
        let written_len = {
            let mut cursor = std::io::Cursor::new(&mut buf[..]);
            let _ = writeln!(
                cursor,
                "version={}\nexception=0x{:08X}\nrva=0x{:X}\npid={}",
                env!("CARGO_PKG_VERSION"),
                code,
                rva,
                pid
            );
            cursor.position() as usize
        };
        if let Ok(h) = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            if h != INVALID_HANDLE_VALUE {
                let mut written = 0u32;
                let _ = WriteFile(h, Some(&buf[..written_len]), Some(&mut written), None);
                let _ = CloseHandle(h);
            }
        }
    }
    0 // EXCEPTION_CONTINUE_SEARCH
}
