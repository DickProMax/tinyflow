use std::path::{Path, PathBuf};

use crate::config::{is_mp4_file, AppConfig, ImportResolution};

/// Computes the single canonical `.mp4` path right alongside the original source file,
/// falling back to `%LOCALAPPDATA%\TinyFlow\optimized\` only if the source has no parent folder.
/// - `ImportResolution::Original` on a non-`.mp4` source produces `<stem>.mp4`.
/// - Each lower-resolution compression preset maps to strictly ONE canonical copy path:
///   `<base>_2k.mp4`, `<base>_1080p.mp4`, or `<base>_720p.mp4` (no `_copy` duplicates!).
pub fn compute_output_path(in_p: &Path, preset: ImportResolution) -> PathBuf {
    let out_dir = in_p
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| AppConfig::config_dir().join("optimized"));
    let raw_stem = in_p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let base_stem = strip_resolution_suffix(raw_stem);

    if preset == ImportResolution::Original && !is_mp4_file(in_p) {
        out_dir.join(format!("{}.mp4", raw_stem))
    } else {
        out_dir.join(format!("{}_{}.mp4", base_stem, preset.file_tag()))
    }
}

/// Returns `Some(existing_path)` if the single allowed copy for `(in_p, preset)` already exists
/// on disk (or if `in_p` itself already is that exact resolution copy), preventing duplicate
/// copies from piling up on disk.
pub fn existing_copy_for_preset(in_p: &Path, preset: ImportResolution) -> Option<PathBuf> {
    let target = compute_output_path(in_p, preset);
    if target
        .to_string_lossy()
        .eq_ignore_ascii_case(&in_p.to_string_lossy())
    {
        return Some(target);
    }
    if target.is_file() && std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0) > 4096 {
        return Some(target);
    }
    None
}


/// Classification of a wallpaper file within its source/derived performance-copy family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CopyVariantKind {
    Source,
    OrigLowVram,
    P1440,
    P1080,
    P720,
    LegacyCopy,
}

impl CopyVariantKind {
    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Source => "SRC",
            Self::OrigLowVram => "Orig",
            Self::P1440 => "2K",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
            Self::LegacyCopy => "Eco",
        }
    }

    pub fn is_derived(self) -> bool {
        self != Self::Source
    }
}

/// Classifies whether `path` is an original source wallpaper or a specific derived copy variant.
pub fn classify_copy_variant(path: &Path) -> CopyVariantKind {
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        if fname.eq_ignore_ascii_case(crate::config::DEFAULT_WALLPAPER_FILENAME) {
            return CopyVariantKind::Source;
        }
    }
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        let lower = stem.to_ascii_lowercase();
        if lower.ends_with("_orig") && lower.len() > 5 {
            return CopyVariantKind::OrigLowVram;
        }
        if lower.ends_with("_2k") && lower.len() > 3 {
            return CopyVariantKind::P1440;
        }
        if lower.ends_with("_1080p") && lower.len() > 6 {
            return CopyVariantKind::P1080;
        }
        if lower.ends_with("_720p") && lower.len() > 5 {
            return CopyVariantKind::P720;
        }
        if (lower.ends_with("_eco") && lower.len() > 4)
            || (lower.ends_with("_copy") && lower.len() > 5)
        {
            return CopyVariantKind::LegacyCopy;
        }
    }
    let lower_full = path.to_string_lossy().to_ascii_lowercase();
    if lower_full.contains(r"\tinyflow\optimized\") {
        CopyVariantKind::LegacyCopy
    } else {
        CopyVariantKind::Source
    }
}

/// Computes a case-insensitive family key pairing a source wallpaper with its TinyFlow derived copies.
pub fn wallpaper_family_key(path: &Path) -> String {
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        if fname.eq_ignore_ascii_case(crate::config::DEFAULT_WALLPAPER_FILENAME) {
            return format!("builtin|{}", path.to_string_lossy().to_ascii_lowercase());
        }
    }
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let base_stem = strip_resolution_suffix(raw_stem).to_ascii_lowercase();
    let lower_full = path.to_string_lossy().to_ascii_lowercase();
    if lower_full.contains(r"\tinyflow\optimized\") {
        return format!("opt|{}", base_stem);
    }
    let parent = path
        .parent()
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    format!("{}|{}", parent, base_stem)
}

/// Unified wallpaper card model folding a source video and its derived performance copies into one entry.
#[derive(Debug, Clone)]
pub struct WallpaperFamily {
    pub key: String,
    /// Canonical path used for thumbnail and clean title (`Source` if present, else highest-tier member).
    pub display_path: String,
    /// Active member path (matches `active_video` if playing, else preferred/first playable member).
    pub active_path: String,
    pub active_kind: CopyVariantKind,
    pub is_active: bool,
    pub source_path: Option<String>,
    pub members: Vec<(CopyVariantKind, String)>,
}

impl WallpaperFamily {
    pub fn derived_count(&self) -> usize {
        self.members.iter().filter(|(k, _)| k.is_derived()).count()
    }

    /// Returns derived copies that can be safely deleted while ALWAYS guaranteeing at least one
    /// playable member survives in the family (matching MotionWallpaper's safe variant policy).
    pub fn cleanable_derived_copies(&self) -> Vec<String> {
        let mut derived: Vec<&(CopyVariantKind, String)> =
            self.members.iter().filter(|(k, _)| k.is_derived()).collect();
        if self.source_path.is_some() {
            derived.into_iter().map(|(_, p)| p.clone()).collect()
        } else if derived.len() > 1 {
            // No source file on disk/library: keep the first (highest-resolution) derived copy!
            derived.drain(1..).map(|(_, p)| p.clone()).collect()
        } else {
            Vec::new()
        }
    }

    pub fn member_paths(&self) -> Vec<String> {
        self.members.iter().map(|(_, p)| p.clone()).collect()
    }

    pub fn contains_path(&self, path: &str) -> bool {
        self.members
            .iter()
            .any(|(_, p)| p.eq_ignore_ascii_case(path))
    }
}

/// Folds raw `config.library` paths into unified `WallpaperFamily` cards preserving first-seen order.
pub fn fold_library_families(library: &[String], active_video: &str) -> Vec<WallpaperFamily> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: std::collections::HashMap<String, Vec<(CopyVariantKind, String)>> =
        std::collections::HashMap::new();

    for path in library {
        let key = wallpaper_family_key(Path::new(path));
        let kind = classify_copy_variant(Path::new(path));
        let entry = grouped.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Vec::new()
        });
        if !entry.iter().any(|(_, existing)| existing.eq_ignore_ascii_case(path)) {
            entry.push((kind, path.clone()));
        }
    }

    let mut out = Vec::with_capacity(order.len());
    for key in order {
        let Some(mut members) = grouped.remove(&key) else {
            continue;
        };
        members.sort_by_key(|(k, _)| *k);
        let source_path = members
            .iter()
            .find(|(k, _)| *k == CopyVariantKind::Source)
            .map(|(_, p)| p.clone());
        let display_path = source_path
            .clone()
            .unwrap_or_else(|| members[0].1.clone());

        let active_match = if !active_video.is_empty() {
            members
                .iter()
                .find(|(_, p)| p.eq_ignore_ascii_case(active_video))
                .cloned()
        } else {
            None
        };
        let (is_active, active_kind, active_path) = if let Some((k, p)) = active_match {
            (true, k, p)
        } else if let Some((k, p)) = members.iter().find(|(k, _)| k.is_derived()) {
            // Prefer the highest-tier optimized derived copy (`_orig` > `_2k` > `_1080p` > `_720p`)
            // over a heavy raw source when clicking an inactive folded wallpaper card.
            (false, *k, p.clone())
        } else {
            (false, members[0].0, members[0].1.clone())
        };

        out.push(WallpaperFamily {
            key,
            display_path,
            active_path,
            active_kind,
            is_active,
            source_path,
            members,
        });
    }
    out
}

/// Reorders all library paths belonging to `families[from]` to the visual slot of `families[to]`,
/// keeping every derived variant grouped cleanly with its parent wallpaper.
pub fn reorder_library_family(
    library: &mut Vec<String>,
    families: &[WallpaperFamily],
    from: usize,
    to: usize,
) -> bool {
    if from == to || from >= families.len() || to >= families.len() {
        return false;
    }
    let mut keys: Vec<String> = families.iter().map(|f| f.key.clone()).collect();
    let moved_key = keys.remove(from);
    keys.insert(to, moved_key);

    let mut rebuilt = Vec::with_capacity(library.len());
    for key in &keys {
        for p in library.iter() {
            if wallpaper_family_key(Path::new(p)) == *key {
                rebuilt.push(p.clone());
            }
        }
    }
    if rebuilt.len() != library.len() {
        return false;
    }
    *library = rebuilt;
    true
}

/// Strips a previously appended TinyFlow resolution tag so re-compressing never stacks suffixes.
pub fn strip_resolution_suffix(stem: &str) -> &str {
    for suffix in ["_720p", "_1080p", "_2k", "_orig", "_eco", "_copy"] {
        if let Some(stripped) = stem.strip_suffix(suffix) {
            if !stripped.is_empty() {
                return stripped;
            }
        }
    }
    stem
}

/// Returns `true` if `path` is a TinyFlow-generated copy (`_orig`, `_2k`, `_1080p`, `_720p`, `_eco`, `_copy`).
/// Built-in default wallpaper (`TinyFlow_Sunset_Waves_2K.mp4`) and plain `<name>.mp4` files are NOT copies.
#[cfg(test)]
pub fn is_compressed_copy_path(path: &Path) -> bool {
    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        if fname.eq_ignore_ascii_case(crate::config::DEFAULT_WALLPAPER_FILENAME) {
            return false;
        }
    }
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = stem.to_ascii_lowercase();
    if ["_orig", "_720p", "_1080p", "_2k", "_eco", "_copy"]
        .iter()
        .any(|suf| lower.ends_with(suf) && lower.len() > suf.len())
    {
        return true;
    }
    let lower_full = path.to_string_lossy().to_ascii_lowercase();
    lower_full.contains(r"\tinyflow\optimized\")
}

/// Returns strictly lower compression presets available for a video of native dimensions `(w, h)`.
/// When dimensions are unknown (`0, 0`), returns all 3 standard presets (`2K`, `1080p`, `720p`).
pub fn lower_compression_presets(w: u32, h: u32) -> Vec<ImportResolution> {
    if w < 2 || h < 2 {
        return vec![
            ImportResolution::P1440,
            ImportResolution::P1080,
            ImportResolution::P720,
        ];
    }
    let long = w.max(h);
    let short = w.min(h);
    let mut out = Vec::new();
    for preset in [
        ImportResolution::P1440,
        ImportResolution::P1080,
        ImportResolution::P720,
    ] {
        if let Some((cap_long, cap_short)) = preset.caps() {
            if long > cap_long || short > cap_short {
                out.push(preset);
            }
        }
    }
    out
}

/// Formats compressed copy resolution & file size cleanly for the hover detail tag.
pub fn format_copy_meta(w: u32, h: u32, size_bytes: u64) -> String {
    let size_str = if size_bytes >= 1024 * 1024 {
        format!("{:.1} MB", size_bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (size_bytes / 1024).max(1))
    };
    if w >= 2 && h >= 2 {
        format!("{}×{} · {}", w, h, size_str)
    } else {
        size_str
    }
}

