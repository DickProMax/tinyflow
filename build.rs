use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/tinyflow.ico");

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let manifest_path = manifest_dir.join("app.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest_path.display()
        );

        let ico_path = manifest_dir.join("assets").join("tinyflow.ico");
        if ico_path.exists() {
            let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
            let res_path = out_dir.join("tinyflow_icon.res");
            compile_ico_to_res(&ico_path, &res_path)
                .expect("failed to compile assets/tinyflow.ico into Win32 .res");
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
    }
}

/// Pure-Rust, zero-dependency Win32 32-bit `.res` compiler for `.ico` files.
/// Emits `RT_ICON` (type 3, IDs 1..=N) and `RT_GROUP_ICON` (type 14, ID 1) so MSVC `link.exe`
/// embeds the multi-resolution icon directly into `tinyflow.exe`'s PE `.rsrc` section without
/// requiring external `rc.exe` discovery or third-party build crates.
fn compile_ico_to_res(ico_path: &Path, res_path: &Path) -> Result<(), String> {
    let ico = fs::read(ico_path).map_err(|e| format!("read ico: {e}"))?;
    if ico.len() < 6 {
        return Err("ico file too small".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let res_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || res_type != 1 || count == 0 {
        return Err("invalid ICO header".into());
    }
    let dir_end = 6 + count * 16;
    if ico.len() < dir_end {
        return Err("truncated ICO directory".into());
    }

    let mut out = Vec::with_capacity(ico.len() + 512);

    // 32-byte Win32 32-bit .RES magic header (empty null resource)
    out.extend_from_slice(&0u32.to_le_bytes()); // DataSize = 0
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize = 32
    out.extend_from_slice(&[0xFF, 0xFF, 0x00, 0x00]); // TYPE = 0
    out.extend_from_slice(&[0xFF, 0xFF, 0x00, 0x00]); // NAME = 0
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0u16.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&0u16.to_le_bytes()); // LanguageId
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics

    // Build RT_GROUP_ICON payload (6-byte header + N * 14-byte GRPICONDIRENTRY)
    let mut group_data = Vec::with_capacity(6 + count * 14);
    group_data.extend_from_slice(&ico[0..6]);

    for i in 0..count {
        let off = 6 + i * 16;
        let bytes_in_res = u32::from_le_bytes([
            ico[off + 8],
            ico[off + 9],
            ico[off + 10],
            ico[off + 11],
        ]) as usize;
        let img_offset = u32::from_le_bytes([
            ico[off + 12],
            ico[off + 13],
            ico[off + 14],
            ico[off + 15],
        ]) as usize;
        let img_end = img_offset
            .checked_add(bytes_in_res)
            .ok_or_else(|| "ICO image offset overflow".to_string())?;
        if img_end > ico.len() {
            return Err(format!("ICO entry {i} out of bounds"));
        }

        let icon_id = (i + 1) as u16;
        // RT_ICON = 3
        push_res_entry(&mut out, 3, icon_id, &ico[img_offset..img_end]);

        // GRPICONDIRENTRY = first 12 bytes of ICONDIRENTRY + 2-byte resource ID
        group_data.extend_from_slice(&ico[off..off + 12]);
        group_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    // RT_GROUP_ICON = 14, resource ID = 1 (Explorer / Start Menu / Taskbar primary exe icon)
    push_res_entry(&mut out, 14, 1, &group_data);

    fs::write(res_path, out).map_err(|e| format!("write res: {e}"))
}

fn push_res_entry(out: &mut Vec<u8>, type_id: u16, name_id: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize (32 bytes for numeric TYPE+NAME)
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0x1030u16.to_le_bytes()); // MOVEABLE | PURE | DISCARDABLE
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // LANG_ENGLISH / SUBLANG_ENGLISH_US
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    // Align next RESOURCEHEADER on a 4-byte boundary
    let pad = (4 - (data.len() % 4)) % 4;
    for _ in 0..pad {
        out.push(0);
    }
}
