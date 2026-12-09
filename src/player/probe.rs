use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::AppConfig;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedCodec {
    H264,
    H264Hi10P,
    H264_422,
    Hevc,
    Av1,
    Vp9,
    Vp8,
    ProRes,
    Flv,
    Gif,
    AnimatedWebp,
    Mjpeg,
    Unknown,
}

impl DetectedCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H264Hi10P => "H.264 10-bit (Hi10P)",
            Self::H264_422 => "H.264 4:2:2",
            Self::Hevc => "HEVC (H.265)",
            Self::Av1 => "AV1",
            Self::Vp9 => "VP9",
            Self::Vp8 => "VP8",
            Self::ProRes => "Apple ProRes",
            Self::Flv => "FLV",
            Self::Gif => "GIF",
            Self::AnimatedWebp => "Animated WebP",
            Self::Mjpeg => "Motion JPEG",
            Self::Unknown => "Unknown",
        }
    }

    /// True if Windows Media Foundation natively cannot decode this codec (even with Store extensions).
    pub fn needs_external_transcode(self) -> bool {
        matches!(
            self,
            Self::H264Hi10P | Self::H264_422 | Self::ProRes | Self::Flv
        )
    }
}

#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub codec: DetectedCodec,
    pub container: &'static str,
    pub store_extension_url: Option<&'static str>,
}

/// Pure-Rust zero-dependency container & codec header inspector.
/// Reads up to 128 KB from the start and (for MP4/MOV whose `moov` sits at EOF) up to 256 KB from the tail.
pub fn probe_media_file(path: &Path) -> ProbeReport {
    let Ok(mut f) = File::open(path) else {
        return ProbeReport {
            codec: DetectedCodec::Unknown,
            container: "Unknown",
            store_extension_url: None,
        };
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let head_len = (len.min(128 * 1024)) as usize;
    let mut head = vec![0u8; head_len];
    if f.read_exact(&mut head).is_err() {
        return ProbeReport {
            codec: DetectedCodec::Unknown,
            container: "Unknown",
            store_extension_url: None,
        };
    }

    let mut tail = Vec::new();
    if len > head_len as u64 {
        let tail_len = ((len - head_len as u64).min(256 * 1024)) as usize;
        if f.seek(SeekFrom::End(-(tail_len as i64))).is_ok() {
            tail.resize(tail_len, 0);
            if f.read_exact(&mut tail).is_err() {
                tail.clear();
            }
        }
    }

    probe_media_bytes(&head, &tail)
}

pub fn probe_media_bytes(head: &[u8], tail: &[u8]) -> ProbeReport {
    if head.len() >= 6 && (&head[0..6] == b"GIF87a" || &head[0..6] == b"GIF89a") {
        return ProbeReport {
            codec: DetectedCodec::Gif,
            container: "GIF",
            store_extension_url: None,
        };
    }

    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        let is_anim = find_subslice(head, b"ANIM").is_some();
        return ProbeReport {
            codec: if is_anim {
                DetectedCodec::AnimatedWebp
            } else {
                DetectedCodec::Unknown
            },
            container: "WebP",
            store_extension_url: None,
        };
    }

    if head.len() >= 4 && &head[0..3] == b"FLV" {
        return ProbeReport {
            codec: DetectedCodec::Flv,
            container: "FLV",
            store_extension_url: None,
        };
    }

    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        let codec = if find_subslice(head, b"MJPG").is_some() || find_subslice(head, b"mjpg").is_some() {
            DetectedCodec::Mjpeg
        } else if find_subslice(head, b"H264").is_some() || find_subslice(head, b"h264").is_some() {
            DetectedCodec::H264
        } else {
            DetectedCodec::Unknown
        };
        return ProbeReport {
            codec,
            container: "AVI",
            store_extension_url: None,
        };
    }

    // EBML header (Matroska / WebM)
    if head.len() >= 4 && head[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        let container = if find_subslice(head, b"webm").is_some() {
            "WebM"
        } else {
            "MKV"
        };
        let (codec, url) = detect_mkv_codec(head).or_else(|| detect_mkv_codec(tail)).unwrap_or((
            DetectedCodec::Unknown,
            None,
        ));
        return ProbeReport {
            codec,
            container,
            store_extension_url: url,
        };
    }

    // ISO BMFF (MP4 / QuickTime MOV / M4V / 3GP)
    if head.len() >= 12 && (&head[4..8] == b"ftyp" || &head[4..8] == b"moov" || &head[4..8] == b"wide")
    {
        let container = if head.len() >= 12 && &head[4..8] == b"ftyp" && &head[8..12] == b"qt  " {
            "MOV"
        } else {
            "MP4/MOV"
        };
        let (codec, url) = detect_isobmff_codec(head)
            .or_else(|| detect_isobmff_codec(tail))
            .unwrap_or((DetectedCodec::Unknown, None));
        return ProbeReport {
            codec,
            container,
            store_extension_url: url,
        };
    }

    // ASF / WMV
    if head.len() >= 4 && head[0..4] == [0x30, 0x26, 0xB2, 0x75] {
        return ProbeReport {
            codec: DetectedCodec::Unknown,
            container: "WMV/ASF",
            store_extension_url: None,
        };
    }

    // MPEG-TS (0x47 sync byte every 188 bytes)
    if head.len() >= 377 && head[0] == 0x47 && head[188] == 0x47 && head[376] == 0x47 {
        return ProbeReport {
            codec: DetectedCodec::Unknown,
            container: "MPEG-TS",
            store_extension_url: None,
        };
    }

    ProbeReport {
        codec: DetectedCodec::Unknown,
        container: "Unknown",
        store_extension_url: None,
    }
}

fn detect_isobmff_codec(buf: &[u8]) -> Option<(DetectedCodec, Option<&'static str>)> {
    // Check Apple ProRes fourccs first (apch=HQ, apcn=422, apcs=LT, apco=Proxy, ap4h/ap4x=4444)
    for tag in [b"apch", b"apcn", b"apcs", b"apco", b"ap4h", b"ap4x"] {
        if find_subslice(buf, tag).is_some() {
            return Some((DetectedCodec::ProRes, None));
        }
    }
    if find_subslice(buf, b"hvc1").is_some() || find_subslice(buf, b"hev1").is_some() {
        return Some((
            DetectedCodec::Hevc,
            Some("ms-windows-store://pdp/?ProductId=9nmzlz57r3t7"),
        ));
    }
    if find_subslice(buf, b"av01").is_some() {
        return Some((
            DetectedCodec::Av1,
            Some("ms-windows-store://pdp/?ProductId=9mvzqvxjbq9v"),
        ));
    }
    if find_subslice(buf, b"vp09").is_some() {
        return Some((
            DetectedCodec::Vp9,
            Some("ms-windows-store://pdp/?ProductId=9n4d0msmp0pt"),
        ));
    }
    if let Some(pos) = find_subslice(buf, b"avcC") {
        // AVCDecoderConfigurationRecord: [0]=version(1), [1]=AVCProfileIndication
        // 110 = High 10 (Hi10P), 122 = High 4:2:2, 244 = High 4:4:4
        if pos + 6 < buf.len() && buf[pos + 4] == 1 {
            let profile = buf[pos + 5];
            if profile == 110 {
                return Some((DetectedCodec::H264Hi10P, None));
            }
            if profile == 122 || profile == 244 {
                return Some((DetectedCodec::H264_422, None));
            }
        }
        return Some((DetectedCodec::H264, None));
    }
    if find_subslice(buf, b"avc1").is_some() || find_subslice(buf, b"avc3").is_some() {
        return Some((DetectedCodec::H264, None));
    }
    if find_subslice(buf, b"jpeg").is_some() || find_subslice(buf, b"mjpa").is_some() {
        return Some((DetectedCodec::Mjpeg, None));
    }
    None
}

fn detect_mkv_codec(buf: &[u8]) -> Option<(DetectedCodec, Option<&'static str>)> {
    if find_subslice(buf, b"V_PRORES").is_some() {
        return Some((DetectedCodec::ProRes, None));
    }
    if find_subslice(buf, b"V_MPEGH/ISO/HEVC").is_some() {
        return Some((
            DetectedCodec::Hevc,
            Some("ms-windows-store://pdp/?ProductId=9nmzlz57r3t7"),
        ));
    }
    if find_subslice(buf, b"V_AV1").is_some() {
        return Some((
            DetectedCodec::Av1,
            Some("ms-windows-store://pdp/?ProductId=9mvzqvxjbq9v"),
        ));
    }
    if find_subslice(buf, b"V_VP9").is_some() {
        return Some((
            DetectedCodec::Vp9,
            Some("ms-windows-store://pdp/?ProductId=9n4d0msmp0pt"),
        ));
    }
    if find_subslice(buf, b"V_VP8").is_some() {
        return Some((DetectedCodec::Vp8, None));
    }
    if find_subslice(buf, b"V_MPEG4/ISO/AVC").is_some() {
        return Some((DetectedCodec::H264, None));
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Checks if a file is a GIF or animated WebP that should be decoded natively via Windows WIC.
pub fn is_wic_animation_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "gif" {
        return true;
    }
    if ext == "webp" {
        return probe_media_file(path).codec == DetectedCodec::AnimatedWebp;
    }
    let rep = probe_media_file(path);
    matches!(rep.codec, DetectedCodec::Gif | DetectedCodec::AnimatedWebp)
}

/// Discovers an optional user-installed `ffmpeg.exe` without bundling any external binary:
/// 1. `%LOCALAPPDATA%\TinyFlow\tools\ffmpeg.exe`
/// 2. Next to `tinyflow.exe` (`ffmpeg.exe` or `tools\ffmpeg.exe`)
/// 3. System `PATH`
/// 4. Common Windows install paths (`C:\ffmpeg\bin\ffmpeg.exe`, Scoop, WinGet).
pub fn find_external_ffmpeg() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.push(AppConfig::config_dir().join("tools").join("ffmpeg.exe"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("ffmpeg.exe"));
            candidates.push(dir.join("tools").join("ffmpeg.exe"));
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            candidates.push(dir.join("ffmpeg.exe"));
        }
    }
    candidates.push(PathBuf::from(r"C:\ffmpeg\bin\ffmpeg.exe"));
    if let Ok(profile) = std::env::var("USERPROFILE") {
        candidates.push(
            PathBuf::from(&profile)
                .join("scoop")
                .join("shims")
                .join("ffmpeg.exe"),
        );
    }

    candidates.into_iter().find(|p| p.is_file())
}

/// Converts any exotic video (FLV, ProRes, H.264 10-bit Hi10P, 4:2:2, MKV, etc.) ONCE into a
/// hardware-friendly 8-bit 4:2:0 H.264 MP4 cached under `%LOCALAPPDATA%\TinyFlow\optimized\`,
/// so all subsequent 24/7 playback runs on zero-shader D3D11VA + MPO with zero ffmpeg overhead.
pub fn transcode_with_external_ffmpeg(ffmpeg: &Path, input_path: &str) -> Result<PathBuf, String> {
    let in_p = Path::new(input_path);
    if !in_p.exists() {
        return Err("source video does not exist".to_string());
    }

    let out_dir = AppConfig::config_dir().join("optimized");
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("mkdir failed: {e}"))?;
    let stem = in_p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let out_path = out_dir.join(format!("{}_compat.mp4", stem));
    let tmp_path = out_dir.join(format!("{}_compat.{}.tmp.mp4", stem, std::process::id()));

    let (cap_long, cap_short) = crate::player::transcode::detect_eco_display_caps();
    // Preserve aspect ratio & orientation, cap to display eco bounds, force even dimensions + yuv420p.
    let vf = format!(
        "scale='if(gte(iw,ih),min(iw,{cap_long}),min(iw,{cap_short}))':'if(gte(iw,ih),min(ih,{cap_short}),min(ih,{cap_long}))':force_original_aspect_ratio=decrease,scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p"
    );

    // Prefer GPU hardware H.264 encoders when available, falling back cleanly to libx264.
    let encoders: &[(&str, &[&str])] = &[
        ("h264_qsv", &["-global_quality", "22"]),
        ("h264_nvenc", &["-preset", "p4", "-cq", "22"]),
        ("h264_amf", &["-quality", "balanced", "-qp_i", "22", "-qp_p", "22"]),
        ("libx264", &["-preset", "fast", "-crf", "20"]),
    ];

    let mut last_err = String::new();
    for (enc, extra) in encoders {
        let _ = std::fs::remove_file(&tmp_path);
        let mut cmd = Command::new(ffmpeg);
        cmd.creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .args(["-y", "-hide_banner", "-loglevel", "error", "-i", input_path])
            .args(["-an", "-sn", "-dn", "-vf", &vf, "-r", "30"])
            .args(["-c:v", enc])
            .args(*extra)
            .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(&tmp_path);

        match cmd.output() {
            Ok(out) if out.status.success() && tmp_path.exists() => {
                if std::fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0) > 1024 {
                    crate::config::atomic_replace_file(&tmp_path, &out_path)
                        .map_err(|e| format!("replace failed: {e}"))?;
                    crate::player::trim_working_set();
                    return Ok(out_path);
                }
                last_err = format!("{enc}: empty output");
            }
            Ok(out) => {
                let err_txt = String::from_utf8_lossy(&out.stderr).trim().to_string();
                last_err = if err_txt.is_empty() {
                    format!("{enc}: exit {:?}", out.status.code())
                } else {
                    format!("{enc}: {err_txt}")
                };
            }
            Err(e) => {
                last_err = format!("spawn ffmpeg failed: {e}");
                break;
            }
        }
    }

    let _ = std::fs::remove_file(&tmp_path);
    Err(last_err)
}

/// Unified eco/compatibility transcoder:
/// - For formats natively readable by Media Foundation, uses the zero-dependency MF hardware encoder first;
/// - For exotic codecs (FLV, ProRes, H.264 10-bit Hi10P, etc.) or when MF fails, seamlessly delegates
///   to an installed `ffmpeg.exe` if present.
pub fn optimize_or_convert_video(input_path: &str) -> Result<PathBuf, String> {
    let report = probe_media_file(Path::new(input_path));
    if !report.codec.needs_external_transcode() {
        if let Ok(out) = crate::player::transcode::optimize_video_for_eco(input_path) {
            return Ok(out);
        }
    }
    if let Some(ffmpeg) = find_external_ffmpeg() {
        return transcode_with_external_ffmpeg(&ffmpeg, input_path);
    }
    if report.codec.needs_external_transcode() {
        return Err(format!(
            "{} requires ffmpeg.exe in %LOCALAPPDATA%\\TinyFlow\\tools\\",
            report.codec.label()
        ));
    }
    crate::player::transcode::optimize_video_for_eco(input_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_gif_flv_webp_prores_hi10p_hevc_av1_headers_accurately() {
        assert_eq!(probe_media_bytes(b"GIF89a\x00\x00", &[]).codec, DetectedCodec::Gif);
        assert_eq!(probe_media_bytes(b"FLV\x01\x01\x00\x00\x00\x09", &[]).codec, DetectedCodec::Flv);
        assert_eq!(
            probe_media_bytes(b"RIFF\x20\x00\x00\x00WEBPVP8X\x00\x00ANIM", &[]).codec,
            DetectedCodec::AnimatedWebp
        );

        // QuickTime MOV with Apple ProRes 422 HQ ('apch') in tail moov
        let mov_head = b"\x00\x00\x00\x14ftypqt  \x00\x00\x00\x00qt  ";
        let prores_tail = b"\x00\x00\x00\x10stsd....apch....";
        let rep_prores = probe_media_bytes(mov_head, prores_tail);
        assert_eq!(rep_prores.container, "MOV");
        assert_eq!(rep_prores.codec, DetectedCodec::ProRes);
        assert!(rep_prores.codec.needs_external_transcode());

        // MP4 with H.264 10-bit Hi10P (avcC version=1, profile_idc=110)
        let mp4_head = b"\x00\x00\x00\x14ftypisom\x00\x00\x00\x00isom";
        let hi10p_tail = b"....avcC\x01\x6e\x00\x29....";
        let rep_hi10p = probe_media_bytes(mp4_head, hi10p_tail);
        assert_eq!(rep_hi10p.codec, DetectedCodec::H264Hi10P);
        assert!(rep_hi10p.codec.needs_external_transcode());

        // MP4 with HEVC (hvc1) -> suggests Microsoft Store HEVC extension
        let hevc_tail = b"....hvc1....";
        let rep_hevc = probe_media_bytes(mp4_head, hevc_tail);
        assert_eq!(rep_hevc.codec, DetectedCodec::Hevc);
        assert!(rep_hevc.store_extension_url.is_some());

        // MKV with AV1
        let mkv_head = b"\x1A\x45\xDF\xA3\x9F....V_AV1....";
        let rep_av1 = probe_media_bytes(mkv_head, &[]);
        assert_eq!(rep_av1.container, "MKV");
        assert_eq!(rep_av1.codec, DetectedCodec::Av1);
        assert!(rep_av1.store_extension_url.is_some());
    }
}
