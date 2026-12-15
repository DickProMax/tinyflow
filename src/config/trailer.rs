use std::fs;
use std::path::{Path, PathBuf};

use super::model::AppConfig;
use super::store::atomic_replace_file;

/// Filename for the extracted 2K seamless-loop default wallpaper in `%LOCALAPPDATA%\TinyFlow`.
pub const DEFAULT_WALLPAPER_FILENAME: &str = "TinyFlow_Sunset_Waves_2K.mp4";
/// 8-byte magic at the end of a self-extracting TinyFlow PE overlay trailer (`[MP4][u64 len][MAGIC]`).
/// Kept outside PE sections so Windows `SEC_IMAGE` loader never maps the 26.9 MB payload into RAM!
pub const TRAILER_MAGIC: &[u8; 8] = b"TFLWMP4\x01";
pub const TRAILER_FOOTER_LEN: u64 = 16;

impl AppConfig {
    /// Path where the built-in 2K seamless-loop default wallpaper is extracted on disk.
    pub fn default_wallpaper_path() -> PathBuf {
        Self::config_dir().join(DEFAULT_WALLPAPER_FILENAME)
    }

    /// Extracts the built-in 2K seamless-loop default wallpaper into `%LOCALAPPDATA%\TinyFlow`
    /// using streaming 64 KB I/O from the PE self-extracting overlay trailer (zero `.rdata` mapping!).
    /// Falls back to `./assets/default_sunset_waves_2k.mp4` during unpacked local `cargo run` sessions.
    pub fn ensure_default_wallpaper_file() -> Option<String> {
        let dir = Self::config_dir();
        fs::create_dir_all(&dir).ok()?;
        let dst = Self::default_wallpaper_path();

        // 1. If running from a self-extracting release binary with a PE trailer, stream-extract
        //    whenever missing or when an upgraded release carries a refreshed payload size.
        if let Ok(exe) = std::env::current_exe() {
            if inspect_exe_trailer(&exe).is_some()
                && extract_trailer_to_file(&exe, &dst).is_ok()
            {
                return Some(dst.to_string_lossy().to_string());
            }
        }

        // 2. Installed stripped binary (< 800 KB): on-disk default MP4 was already extracted prior to stripping.
        if let Ok(meta) = fs::metadata(&dst) {
            if meta.len() > 4096 {
                return Some(dst.to_string_lossy().to_string());
            }
        }

        // 3. Unpacked local dev fallback (`cargo run` from workspace root).
        let dev_asset = Path::new("assets").join("default_sunset_waves_2k.mp4");
        if dev_asset.is_file() {
            let tmp = dir.join(format!(
                "{}.{}.tmp",
                DEFAULT_WALLPAPER_FILENAME,
                std::process::id()
            ));
            if stream_copy_n(&dev_asset, 0, fs::metadata(&dev_asset).ok()?.len(), &tmp).is_ok()
                && atomic_replace_file(&tmp, &dst).is_ok()
            {
                return Some(dst.to_string_lossy().to_string());
            }
        }

        None
    }

    /// Seeds the built-in 2K default wallpaper once (or whenever both active video and library are empty).
    /// Existing users keep their current active wallpaper untouched while receiving the built-in
    /// 2K loop in their library; if they later remove it, `default_wallpaper_seeded` prevents re-adding.
    /// If the built-in wallpaper is still present in the library/active slot, upgrades automatically
    /// refresh the on-disk file when the embedded asset changes.
    pub fn seed_builtin_default_wallpaper(&mut self) -> bool {
        let completely_empty = self.video_path.is_empty() && self.library.is_empty();
        let default_str = Self::default_wallpaper_path().to_string_lossy().to_string();
        let referenced = self.video_path.eq_ignore_ascii_case(&default_str)
            || self
                .library
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&default_str));

        if self.default_wallpaper_seeded && !completely_empty {
            if referenced {
                let _ = Self::ensure_default_wallpaper_file();
            }
            return false;
        }
        let Some(path) = Self::ensure_default_wallpaper_file() else {
            return false;
        };
        let mut changed = false;
        if !self.default_wallpaper_seeded {
            self.default_wallpaper_seeded = true;
            changed = true;
        }
        if !self.library.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
            self.library.push(path.clone());
            changed = true;
        }
        if self.video_path.is_empty() {
            self.video_path = path;
            changed = true;
        }
        changed
    }

}

/// Inspects a PE executable for an appended self-extracting TinyFlow MP4 trailer.
/// Returns `Some((pure_exe_len, mp4_payload_len))` if a valid `[MP4][u64 LE len][TFLWMP4\x01]`
/// overlay is present after the PE image and begins with an ISO BMFF `ftyp` header.
pub fn inspect_exe_trailer(exe_path: &Path) -> Option<(u64, u64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(exe_path).ok()?;
    let total_len = f.metadata().ok()?.len();
    if total_len < 64 + TRAILER_FOOTER_LEN + 16 {
        return None;
    }

    let mut mz = [0u8; 2];
    f.read_exact(&mut mz).ok()?;
    if &mz != b"MZ" {
        return None;
    }

    f.seek(SeekFrom::End(-(TRAILER_FOOTER_LEN as i64))).ok()?;
    let mut footer = [0u8; 16];
    f.read_exact(&mut footer).ok()?;
    if &footer[8..16] != TRAILER_MAGIC {
        return None;
    }

    let payload_len = u64::from_le_bytes([
        footer[0], footer[1], footer[2], footer[3], footer[4], footer[5], footer[6], footer[7],
    ]);
    if payload_len < 16 {
        return None;
    }

    let payload_offset = total_len
        .checked_sub(TRAILER_FOOTER_LEN)?
        .checked_sub(payload_len)?;
    if payload_offset < 64 {
        return None;
    }

    f.seek(SeekFrom::Start(payload_offset + 4)).ok()?;
    let mut ftyp = [0u8; 4];
    f.read_exact(&mut ftyp).ok()?;
    if &ftyp != b"ftyp" {
        return None;
    }

    Some((payload_offset, payload_len))
}

/// Streams `[offset .. offset + len]` from `src_path` into `dst_path` using a fixed 64 KB stack buffer
/// (zero multi-megabyte heap allocation, zero PE image working-set pollution).
fn stream_copy_n(src_path: &Path, offset: u64, len: u64, dst_path: &Path) -> std::io::Result<u64> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut src = fs::File::open(src_path)?;
    if offset > 0 {
        src.seek(SeekFrom::Start(offset))?;
    }
    let mut dst = fs::File::create(dst_path)?;
    let mut buf = [0u8; 64 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = src.read(&mut buf[..to_read])?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated stream source",
            ));
        }
        dst.write_all(&buf[..n])?;
        remaining -= n as u64;
    }
    dst.flush()?;
    Ok(len)
}

/// Extracts the self-extracting MP4 trailer from `exe_path` into `dst_mp4` atomically,
/// skipping disk writes if `dst_mp4` already exists with the exact matching payload length.
pub fn extract_trailer_to_file(exe_path: &Path, dst_mp4: &Path) -> std::io::Result<u64> {
    let (offset, len) = inspect_exe_trailer(exe_path).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no valid TinyFlow MP4 trailer")
    })?;

    if let Ok(meta) = fs::metadata(dst_mp4) {
        if meta.len() == len {
            return Ok(len);
        }
    }

    let parent = dst_mp4.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".tinyflow_trailer_extract_{}.tmp",
        std::process::id()
    ));
    stream_copy_n(exe_path, offset, len, &tmp)?;
    atomic_replace_file(&tmp, dst_mp4)?;
    Ok(len)
}

/// Copies `src_exe` to `dst_exe` while automatically stripping any appended MP4 trailer so the
/// installed resident `%LOCALAPPDATA%\TinyFlow\tinyflow.exe` stays a pure `< 800 KB` micro-engine.
pub fn copy_exe_stripped(src_exe: &Path, dst_exe: &Path) -> std::io::Result<u64> {
    let pure_len = match inspect_exe_trailer(src_exe) {
        Some((pure_exe_len, _)) => pure_exe_len,
        None => fs::metadata(src_exe)?.len(),
    };
    stream_copy_n(src_exe, 0, pure_len, dst_exe)
}

/// Appends `mp4_path` + 16-byte self-extracting trailer footer onto the pure PE portion of
/// `base_exe` (idempotent if `base_exe` already carries a trailer) and writes `out_exe` atomically.
pub fn pack_exe_with_trailer(
    base_exe: &Path,
    mp4_path: &Path,
    out_exe: &Path,
) -> std::io::Result<u64> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let pure_len = match inspect_exe_trailer(base_exe) {
        Some((pure_exe_len, _)) => pure_exe_len,
        None => fs::metadata(base_exe)?.len(),
    };

    let mut mp4 = fs::File::open(mp4_path)?;
    let mp4_len = mp4.metadata()?.len();
    if mp4_len < 16 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "MP4 asset too small",
        ));
    }
    let mut hdr = [0u8; 8];
    mp4.read_exact(&mut hdr)?;
    if &hdr[4..8] != b"ftyp" {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "asset is not a valid ISO BMFF MP4 (missing ftyp)",
        ));
    }
    mp4.seek(SeekFrom::Start(0))?;

    let parent = out_exe.parent().unwrap_or_else(|| Path::new("."));
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }
    let tmp = parent.join(format!(".tinyflow_pack_{}.tmp", std::process::id()));

    {
        let mut base = fs::File::open(base_exe)?;
        let mut out = fs::File::create(&tmp)?;
        let mut buf = [0u8; 64 * 1024];

        let mut rem = pure_len;
        while rem > 0 {
            let chunk = (rem as usize).min(buf.len());
            let n = base.read(&mut buf[..chunk])?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated base executable",
                ));
            }
            out.write_all(&buf[..n])?;
            rem -= n as u64;
        }

        loop {
            let n = mp4.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
        }

        out.write_all(&mp4_len.to_le_bytes())?;
        out.write_all(TRAILER_MAGIC)?;
        out.flush()?;
    }

    let total = pure_len + mp4_len + TRAILER_FOOTER_LEN;
    atomic_replace_file(&tmp, out_exe)?;
    Ok(total)
}

